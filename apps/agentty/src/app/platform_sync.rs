//! Sessions' tasks on a platform's Sync, the account's shared record of the
//! work its sessions do on every computer it is signed in on.
//!
//! This is unrelated to syncing a project with its default branch. It runs
//! only while the latest account answer enables Sync, and only for a
//! project that names its Sync project (`app/sync_project.rs`): the
//! sessions of any other project start no task. While the first
//! message of a session is processed, before the session starts, a
//! background request asks the platform whether that work exists: when it
//! does not, the session takes a new or matching open task and starts;
//! when another session holds it, the session stays unstarted, with its
//! prompt retained, until the user takes the task over or starts separate
//! work, also after Sync refused such a takeover; and any other answer
//! starts the session without a task. A held task then hears of activity
//! when each turn starts and ends, is finished when the session is merged
//! or done, and is released when the session is deleted or canceled. A
//! finish confirms no acceptance criterion, since
//! nobody told Agentty that one was checked. A milestone's closing check is
//! therefore released instead: only its agent, through the session's Sync
//! MCP proxy, finishes it with the criteria it compared. No request delays
//! or fails the user's action, and none is repeated after a failure, except
//! the finish or release of an ended session, as described below.
//!
//! Every request runs in the background and reports through
//! [`AppEvent::PlatformTaskUpdated`]. The text a request takes from a
//! session is built in `domain::platform_sync`; requests about a held task
//! also carry its claim and the session's branch and review request links.
//! Of an answer's text, the milestone and context of the task a session
//! took reach its agent as fenced reference data (`load_task_context`), and
//! the title of a task taken from the queue is part of the session's first
//! prompt. Everything else is shown only in the session's transient output.
//! What an agent itself sends and reads through the Sync tools passes
//! `infra::sync_mcp_proxy` instead.
//!
//! The first message records a `checking` row and sends its start request in
//! the background, beside workspace preparation. Every start of a first
//! turn, direct or through a prepared prompt, checks that row and holds the
//! prompt until `PlatformTaskUpdated` resolves it, whether or not Sync is on
//! by then. Forks reply instead of starting, so they take no task. An
//! answer stores its claim only while the sign-in it was sent under lasts,
//! and the session then starts from its workspace preparation, which takes
//! over the kept prompt and keeps it with its images when the start fails.
//!
//! Each session reload finishes or releases the tasks that sessions which
//! reached `Merged`, `Done`, or `Canceled` still hold on this platform. The
//! claim leaves its row only once Sync accepts that, or says that the
//! session no longer holds the task; [`TaskSettlement`] keeps a reload from
//! sending it twice meanwhile. A refusal is shown in the session until the
//! task is settled, and the next account answer sends the request again.
//!
//! A finish refused because a person changed what an agent decided also waits
//! for the user, who confirms with a key that the work follows the answers
//! shown. The confirmation belongs to that one key press: it is stored
//! nowhere, no repeated request carries it, and it is sent only after Sync
//! named the same answers again.
//!
//! Startup marks unanswered starts `interrupted` instead of repeating them, and
//! moves the kept prompt of an answered start that never ran into a failed
//! workspace preparation.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use ag_contracts::TaskMilestone;
use ag_git::GitClient;

use crate::app::{App, AppError, AppEvent, spawn};
use crate::domain::platform_sync::{
    PlatformTaskChoice, finish_summary, is_closing_check, last_active_text, milestone_line,
    session_label, sync_repository, work_brief, work_title,
};
use crate::domain::session::{Session, Status};
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::transient_message::{
    TransientMessage, TransientMessageAnchor, TransientMessageBody, TransientMessageLifecycle,
    TransientMessageSlot,
};
use crate::domain::turn_prompt::TurnPrompt;
use crate::infra::db::{
    AppRepositories, NewPlatformTask, PlatformTaskClaim, PlatformTaskName, PlatformTaskRow,
    PlatformTaskState, SessionPreparationState, SettledPlatformTask,
};
use crate::infra::platform::{
    AccessToken, ChangedAnswer, ClaimId, PlatformClient, SyncError, SyncHolder, SyncStart,
    SyncTask, SyncTaskLink, SyncTaskRef, SyncWork,
};

/// Shown while the start request runs.
const CHECKING: &str =
    "Asking the platform's Sync whether another session already works on this...";
/// Shown while a finish runs that the user confirmed after a changed decision.
const FINISHING: &str = "Finishing the task on the platform's Sync...";
/// Shown when Agentty quit before the start request was answered.
const INTERRUPTED: &str = "Agentty quit before the platform's Sync answered whether another \
                           session already works on this, so this session has not started.\nPress \
                           s to ask again. Your saved prompt is retained.";
/// Shown when the repository names no host and path the platform accepts.
const NO_REPOSITORY: &str = "This session started without a task on the platform's Sync: its \
                             repository has no `origin` remote that names a host and a path.";
/// Shown when the platform no longer offers Sync to the account.
const SYNC_DISABLED: &str =
    "This session started without a task: the platform no longer offers Sync to this account.";
/// Shown when the Sync project a project names changed before a waiting start
/// was asked again.
const NO_PROJECT: &str = "This session started without a task: the Sync project its project names \
                          changed while the start waited.";
/// Names a holding session whose client gave it no label.
const UNLABELLED_HOLDER: &str = "a session without a label";
/// Shown when the session's task could not be read as its answer came.
const UNREADABLE: &str = "This session started without a task on the platform's Sync: Agentty \
                          could not read the session's task.";
/// Shown when a choice is made after Sync stopped being offered.
const SYNC_OFF: &str =
    "The platform's Sync is off for this account now, so this session started without a task.";

/// Shown below a changed decision that the user confirms while Sync is off.
const CONFIRMATION_SYNC_OFF: &str = "The platform's Sync is off for this account now, so your \
                                     confirmation was not sent. Agentty asks again the next time \
                                     it checks the account.";

/// Shared latest platform Sync access snapshot observed by background session
/// workers while Sync is enabled for the active sign-in.
pub(crate) type SyncAccessSlot = Arc<std::sync::Mutex<Option<SyncAccess>>>;

/// What a Sync request needs while the latest account answer enables
/// Sync.
#[derive(Clone)]
pub(crate) struct SyncAccess {
    /// Client for the platform.
    pub(crate) client: Arc<dyn PlatformClient>,
    /// Address of the platform, the only one a claim goes to.
    pub(crate) platform_url: String,
    /// Sign-in and account answer the access belongs to.
    pub(crate) ticket: SyncTicket,
    /// Access token of the sign-in.
    pub(crate) token: AccessToken,
}

/// The sign-in and account answer a Sync request was sent under, so its
/// answer can be matched against what holds when it arrives.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SyncTicket {
    /// Account answers applied when the request was sent.
    pub(crate) account_answer: u64,
    /// Sign-ins ended when the request was sent.
    pub(crate) sign_in: u64,
}

/// What the user chose for a session its platform task holds back.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PlatformTaskAnswer {
    /// Ask again after an interrupted start.
    AskAgain,
    /// Start the work as separate from the task another session holds.
    SeparateWork,
    /// Take the task over from the session holding it.
    TakeOver,
}

/// How the finish or release of an ended session's task stands.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum TaskSettlement {
    /// The session was deleted before the answer came. The claim, which no
    /// row keeps any more, gives the task back when the answer is a refusal.
    Deleted(PlatformTaskClaim),
    /// Sync did not accept it, and an account answer came since, so it is
    /// sent again.
    Due,
    /// Sync did not accept it, so the session keeps its claim and shows the
    /// notice, which says why.
    Refused {
        /// The answers that a person gave in place of an agent's decisions,
        /// when Sync refused for them: the user can confirm that the work
        /// follows them.
        answers: Vec<ChangedAnswer>,
        /// Text the session shows.
        notice: String,
    },
    /// It was sent and has no answer yet.
    Sent {
        /// Whether Sync refused it before, so the session may still show
        /// that refusal.
        is_retry: bool,
    },
}

impl TaskSettlement {
    /// Returns the answers the user can confirm that the work follows, none
    /// unless Sync refused the finish for them.
    pub(crate) fn changed_answers(&self) -> &[ChangedAnswer] {
        match self {
            Self::Refused { answers, .. } => answers,
            Self::Deleted(_) | Self::Due | Self::Sent { .. } => &[],
        }
    }

    /// Returns whether the session may show a refusal that would be untrue
    /// once its task is settled or its claim is forgotten.
    fn may_show_refusal(&self) -> bool {
        matches!(
            self,
            Self::Due | Self::Refused { .. } | Self::Sent { is_retry: true }
        )
    }
}

/// Answer of a background Sync request delivered to the reducer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum PlatformTaskUpdate {
    /// A start request was answered, or failed before or without one.
    Started {
        /// The task the session now holds, or why it holds none.
        result: Box<Result<SyncStart, StartFailure>>,
        /// Session that asked.
        session_id: String,
        /// Sign-in and account answer the request was sent under.
        ticket: SyncTicket,
    },
    /// A request about a held task found that the session no longer holds
    /// it.
    Lost {
        /// [`SyncError::ClaimLost`] or [`SyncError::TaskClosed`].
        error: SyncError,
        /// Session that held the task.
        session_id: String,
    },
    /// The finish or release of an ended session's task was answered.
    Settled {
        /// How the session's end settles the task.
        kind: SettlementKind,
        /// Number of the task.
        number: u64,
        /// Whether Sync accepted it.
        result: Result<(), SyncError>,
        /// Session that holds the task.
        session_id: String,
        /// Sign-in and account answer the request was sent under.
        ticket: SyncTicket,
    },
    /// The platform no longer offers Sync to the account.
    Disabled {
        /// Sign-in and account answer the request was sent under.
        ticket: SyncTicket,
    },
}

/// Why a start request gave the session no task.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum StartFailure {
    /// The repository names no host and path the platform accepts, so no
    /// request was sent.
    NoRepository,
    /// The platform answered that the account has no Sync project with the
    /// key `project`, which the request named.
    ProjectUnavailable { error: SyncError, project: String },
    /// The platform refused, failed, or did not answer.
    Sync(SyncError),
    /// Sync refused to take over the task `held` names, for `reason`.
    TakeoverRefused { held: HeldWork, reason: String },
    /// The answer came after the sign-in it was sent under ended, so its
    /// claim, if any, is dropped.
    SignedOut,
    /// The session's task could not be read when the answer came, so its
    /// claim, if any, is dropped.
    Unreadable,
}

/// A task and the session last known to hold it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct HeldWork {
    /// The session holding it.
    holder: SyncHolder,
    /// The task it holds, boxed to keep a start's answer small.
    task: Box<SyncTask>,
}

impl HeldWork {
    /// Returns task `number` of `project`, which the conflict `task`
    /// records.
    fn from_conflict(task: &PlatformTaskRow, project: &str, number: u64) -> Self {
        let last_active_ms = ConflictView::from_task(task).last_active_ms;

        Self {
            holder: SyncHolder {
                last_activity_at_ms: last_active_ms.unwrap_or_default(),
                session: task.holder_session.clone(),
            },
            task: Box::new(SyncTask {
                context: None,
                milestone: task.milestone.clone(),
                number,
                project: project.to_string(),
                title: task.task_title.clone().unwrap_or_default(),
                url: task.task_url.clone(),
            }),
        }
    }
}

/// One start request: the work to describe and the session label.
struct StartRequest {
    brief: String,
    not_duplicates: Vec<u64>,
    project: String,
    repository_dir: PathBuf,
    session: String,
    /// Task to take over, as the conflict named it, so a refusal can show
    /// that conflict again.
    takeover: Option<HeldWork>,
    title: String,
}

impl App {
    /// Returns whether the first turn of `session_id`, about to start with
    /// `prompt`, waits for the platform's Sync: while the start request is
    /// answered, after a conflict, or after an interrupted request. The
    /// first call for a session sends the start request, when the account
    /// answer enables Sync and the message has text.
    ///
    /// A waiting session waits whether or not Sync is on now, or known yet
    /// after a launch: a running request resolves when it is answered, and
    /// only the user's choice resolves a conflict or an interrupted check.
    pub(crate) async fn platform_task_holds_start(
        &mut self,
        session_id: &str,
        prompt: &TurnPrompt,
    ) -> bool {
        let task = self
            .services
            .db()
            .platform_tasks()
            .load_platform_task(session_id)
            .await
            .ok()
            .flatten();
        match task {
            None => self.begin_platform_task(session_id, prompt).await,
            Some(task) => task.state != PlatformTaskState::Resolved,
        }
    }

    /// Drops the copy of the first prompt the platform task kept, once the
    /// session's start took it over.
    pub(crate) async fn forget_platform_task_prompt(&self, session_id: &str) {
        let _ = self
            .services
            .db()
            .platform_tasks()
            .take_platform_task_prompt(session_id)
            .await;
    }

    /// Sends the start request for the first message `prompt` of the
    /// `Draft` session `session_id` when the account answer enables Sync,
    /// its project names a Sync project, the session has no platform task
    /// yet, and the message has text.
    /// Returns whether a request is now on its way, so the session's start
    /// waits for it.
    pub(crate) async fn begin_platform_task(
        &mut self,
        session_id: &str,
        prompt: &TurnPrompt,
    ) -> bool {
        let is_first_message = self
            .sessions
            .session_for_id(session_id)
            .is_some_and(|session| session.status == Status::Draft);
        let Some(access) = self.platform.sync_access().filter(|_| is_first_message) else {
            return false;
        };
        let Some(title) = work_title(&prompt.text) else {
            return false;
        };
        let Some(project) = self.session_sync_project(session_id).await else {
            return false;
        };
        let brief = work_brief(&prompt.text);
        let begun = self
            .services
            .db()
            .platform_tasks()
            .begin_platform_task(NewPlatformTask {
                brief: &brief,
                platform_url: &access.platform_url,
                session_id,
                title: &title,
            })
            .await
            .unwrap_or(false);
        if !begun {
            return false;
        }
        let request = self
            .start_request(session_id, project, title, brief, None, Vec::new())
            .await;
        self.send_platform_task_start(session_id, access, request);

        true
    }

    /// Keeps `prompt` with the session's platform task until the start is
    /// answered, for a start no other store holds.
    ///
    /// # Errors
    /// Returns an error when a first prompt is already waiting.
    pub(crate) async fn save_platform_task_prompt(
        &self,
        session_id: &str,
        prompt: &TurnPrompt,
    ) -> Result<(), AppError> {
        let prompt =
            serde_json::to_string(prompt).map_err(|error| AppError::Workflow(error.to_string()))?;
        let saved = self
            .services
            .db()
            .platform_tasks()
            .save_platform_task_prompt(session_id, &prompt)
            .await?;
        if !saved {
            return Err(AppError::Workflow(
                "A first prompt is already waiting for the platform's Sync.".to_string(),
            ));
        }

        Ok(())
    }

    /// Takes the task over from the session holding it, after a conflict.
    pub(crate) async fn take_over_platform_task(&mut self, session_id: &str) {
        self.answer_platform_task(session_id, PlatformTaskAnswer::TakeOver)
            .await;
    }

    /// Starts the work as separate from the task another session holds,
    /// after a conflict.
    pub(crate) async fn start_separate_platform_work(&mut self, session_id: &str) {
        self.answer_platform_task(session_id, PlatformTaskAnswer::SeparateWork)
            .await;
    }

    /// Asks the platform's Sync again after Agentty quit before it
    /// answered.
    pub(crate) async fn ask_platform_task_again(&mut self, session_id: &str) {
        self.answer_platform_task(session_id, PlatformTaskAnswer::AskAgain)
            .await;
    }

    /// Applies one answer of a background Sync request.
    pub(crate) async fn apply_platform_task_update(&mut self, update: PlatformTaskUpdate) {
        match update {
            PlatformTaskUpdate::Started {
                result,
                session_id,
                ticket,
            } => {
                self.apply_platform_task_start(&session_id, *result, ticket)
                    .await;
            }
            PlatformTaskUpdate::Lost { error, session_id } => {
                self.lose_platform_task(&session_id, &error).await;
            }
            PlatformTaskUpdate::Settled {
                kind,
                number,
                result,
                session_id,
                ticket,
            } => {
                self.apply_platform_task_settlement(&session_id, number, kind, result, ticket)
                    .await;
            }
            PlatformTaskUpdate::Disabled { ticket } => self.platform.disable_sync(ticket),
        }
    }

    /// Forgets the claim of `session_id`, which Sync said with `error` no
    /// longer holds its task, and tells the user.
    async fn lose_platform_task(&mut self, session_id: &str, error: &SyncError) {
        let number = self
            .take_claim(session_id)
            .await
            .map_or_else(String::new, |claim| format!(" #{}", claim.task_number));
        let notice = if *error == SyncError::ClaimLost {
            format!(
                "This session no longer holds task{number} on the platform's Sync, so it no \
                 longer reports its work there: another session took the task over, or its claim \
                 was released, by this session's agent or by Sync after days without activity."
            )
        } else {
            format!(
                "Task{number} was finished or canceled on the platform's Sync, so this session no \
                 longer reports its work there."
            )
        };
        self.post_platform_task_notice(session_id, notice);
    }

    /// Applies the answer to the settlement, of kind `kind` and sent under
    /// `ticket`, of task `number` that the ended session `session_id` holds:
    /// its claim is forgotten once Sync accepted the settlement, which also
    /// replaces an earlier refusal, and any refusal but a lost task keeps the
    /// claim and is shown. When the session was deleted meanwhile, a refusal
    /// gives the task back instead. The answer is dropped when its sign-in
    /// ended meanwhile.
    async fn apply_platform_task_settlement(
        &mut self,
        session_id: &str,
        number: u64,
        kind: SettlementKind,
        result: Result<(), SyncError>,
        ticket: SyncTicket,
    ) {
        let is_retry = match self.platform.end_task_settlement(session_id) {
            Some(TaskSettlement::Sent { is_retry }) => is_retry,
            Some(TaskSettlement::Deleted(claim)) => {
                self.settle_deleted_session_task(session_id, claim, &result, ticket);

                return;
            }
            _ => return,
        };
        match result {
            Ok(()) => {
                self.take_claim(session_id).await;
                if kind == SettlementKind::ReleaseClosingCheck {
                    let notice = format!(
                        "This session ended without finishing the closing check, task #{number} \
                         on the platform's Sync, so Agentty released it. Its milestone stays open \
                         until a session finishes the check."
                    );
                    self.post_platform_task_notice(session_id, notice);
                } else if is_retry {
                    let notice = format!(
                        "Task #{number} is now {} on the platform's Sync.",
                        kind.outcome()
                    );
                    self.post_platform_task_notice(session_id, notice);
                }
            }
            Err(error @ (SyncError::ClaimLost | SyncError::TaskClosed)) => {
                self.lose_platform_task(session_id, &error).await;
            }
            Err(error) => {
                let notice = refused_settlement_notice(kind, number, &error);
                if error == SyncError::SyncDisabled {
                    self.platform.disable_sync(ticket);
                }
                let answers = match error {
                    SyncError::DecisionChanged { answers, .. } => answers,
                    _ => Vec::new(),
                };
                self.platform.set_task_settlement(
                    session_id,
                    TaskSettlement::Refused {
                        answers,
                        notice: notice.clone(),
                    },
                );
                self.post_platform_task_notice(session_id, notice);
            }
        }
    }

    /// Applies the late answer `result` to the settlement, sent under
    /// `ticket`, of the task that the deleted session `session_id` held with
    /// `claim`: any refusal but a lost task gives the task back.
    fn settle_deleted_session_task(
        &mut self,
        session_id: &str,
        claim: PlatformTaskClaim,
        result: &Result<(), SyncError>,
        ticket: SyncTicket,
    ) {
        match result {
            Ok(()) | Err(SyncError::ClaimLost | SyncError::TaskClosed) => return,
            Err(SyncError::SyncDisabled) => self.platform.disable_sync(ticket),
            Err(_) => {}
        }
        if let Some(access) = self.platform.sync_access() {
            let (task_ref, claim_id) = claim_parts(claim);
            send_release(
                &access,
                self.services.event_sender(),
                session_id.to_string(),
                task_ref,
                claim_id,
            );
        }
    }

    /// Forgets every settlement of an ended session's task, as the end of
    /// the sign-in forgets their claims, and the refusals shown for them.
    pub(crate) fn forget_task_settlements(&mut self) {
        for (session_id, settlement) in self.platform.take_task_settlements() {
            if settlement.may_show_refusal()
                && let Some(session) = self.sessions.state_mut().session_mut_for_id(&session_id)
            {
                session
                    .transient_messages
                    .retract(TransientMessageSlot::PlatformSync);
            }
        }
        self.mark_dirty();
    }

    /// Removes and returns the claim of `session_id` when this platform
    /// issued it.
    async fn take_claim(&self, session_id: &str) -> Option<PlatformTaskClaim> {
        self.services
            .db()
            .platform_tasks()
            .take_platform_task_claim(session_id, &self.platform.view().platform_url)
            .await
            .ok()
            .flatten()
    }

    /// Reports activity of the task `session_id` holds, as each turn
    /// start and end does.
    pub(crate) async fn report_platform_task_activity(&mut self, session_id: &str) {
        let Some((access, task_ref, claim_id)) = self.held_claim_access(session_id).await else {
            return;
        };
        let event_tx = self.services.event_sender();
        let session_id = session_id.to_string();
        spawn::spawn_detached(async move {
            let result = access
                .client
                .report_sync_activity(&access.token, &task_ref, &claim_id)
                .await;
            if let Some(update) = failure_update(&session_id, access.ticket, result) {
                let _ = event_tx.send(AppEvent::PlatformTaskUpdated { update });
            }
        });
    }

    /// Adds or removes links on the task `session_id` holds without blocking
    /// or retrying.
    pub(crate) async fn report_platform_task_links(
        &mut self,
        session_id: &str,
        add: Vec<SyncTaskLink>,
        remove: Vec<String>,
    ) {
        if add.is_empty() && remove.is_empty() {
            return;
        }
        let Some((access, task_ref, claim_id)) = self.held_claim_access(session_id).await else {
            return;
        };
        let event_tx = self.services.event_sender();
        let session_id = session_id.to_string();
        spawn::spawn_detached(async move {
            let result = access
                .client
                .edit_sync_task_links(&access.token, &task_ref, &claim_id, &add, &remove)
                .await;
            if let Some(update) = failure_update(&session_id, access.ticket, result) {
                let _ = event_tx.send(AppEvent::PlatformTaskUpdated { update });
            }
        });
    }

    /// Pushes the worktree branch link for the task `session_id` holds, if any.
    pub(crate) async fn report_platform_task_branch(&mut self, session_id: &str) {
        let branch_name = self.sessions.detect_session_branch_name(session_id).await;
        self.report_platform_task_links(
            session_id,
            vec![SyncTaskLink::branch(branch_name)],
            Vec::new(),
        )
        .await;
    }

    /// Pushes the worktree branch link when `session_id`'s worktree newly
    /// became available during a lazy draft start.
    pub(crate) async fn report_platform_task_branch_if_newly_ready(
        &mut self,
        session_id: &str,
        was_available: bool,
    ) {
        if !was_available
            && self.sessions.state().session_worktree_available(session_id) == Some(true)
        {
            self.report_platform_task_branch(session_id).await;
        }
    }

    /// Finishes the held tasks of sessions that were merged or are done,
    /// with their criteria unconfirmed, and releases those of canceled
    /// sessions. A closing check is released either way: still held, its
    /// agent did not confirm the milestone's criteria, so it waits for the
    /// next session that compares them. A task whose settlement was sent
    /// already is not sent again; when Sync refused it, a session loaded
    /// since then shows why.
    pub(crate) async fn settle_platform_tasks(&mut self) {
        let Some(access) = self.platform.sync_access() else {
            return;
        };
        let settled = self
            .services
            .db()
            .platform_tasks()
            .load_settled_platform_tasks(&access.platform_url)
            .await
            .unwrap_or_default();
        for task in settled {
            match self.platform.task_settlement(&task.session_id).cloned() {
                settlement @ (None | Some(TaskSettlement::Due)) => {
                    let is_retry = settlement.is_some();
                    self.platform
                        .set_task_settlement(&task.session_id, TaskSettlement::Sent { is_retry });
                    send_settlement(&access, self.services.event_sender(), task, Vec::new());
                }
                Some(TaskSettlement::Refused { notice, .. }) => {
                    let is_unseen =
                        self.sessions
                            .session_for_id(&task.session_id)
                            .is_some_and(|session| {
                                session
                                    .transient_messages
                                    .get(TransientMessageSlot::PlatformSync)
                                    .is_none()
                            });
                    if is_unseen {
                        self.post_platform_task_notice(&task.session_id, notice);
                    }
                }
                Some(TaskSettlement::Deleted(_) | TaskSettlement::Sent { .. }) => {}
            }
        }
    }

    /// Finishes the task of the ended session `session_id` once more, now that
    /// the user confirmed that the work follows the answers the session shows.
    /// It does nothing unless the session shows such answers, and while Sync is
    /// off it sends nothing and says so.
    pub(crate) async fn confirm_changed_decision(&mut self, session_id: &str) {
        let Some(TaskSettlement::Refused { answers, notice }) =
            self.platform.task_settlement(session_id).cloned()
        else {
            return;
        };
        if answers.is_empty() {
            return;
        }
        let Some(access) = self.platform.sync_access() else {
            self.post_platform_task_notice(
                session_id,
                format!("{notice}\n{CONFIRMATION_SYNC_OFF}"),
            );

            return;
        };
        let settled = self
            .services
            .db()
            .platform_tasks()
            .load_settled_platform_tasks(&access.platform_url)
            .await
            .unwrap_or_default();
        let Some(task) = settled
            .into_iter()
            .find(|task| task.session_id == session_id)
        else {
            return;
        };
        self.show_platform_task_notice(
            session_id,
            TransientMessageBody::Loading(FINISHING.to_string()),
            None,
        );
        self.platform
            .set_task_settlement(session_id, TaskSettlement::Sent { is_retry: true });
        send_settlement(&access, self.services.event_sender(), task, answers);
    }

    /// Releases the task `session_id` holds before the session is deleted,
    /// reading the claim before its row disappears. While a finish or release
    /// of an ended session still waits for its answer, nothing else is sent:
    /// the claim is kept until then, to give the task back when Sync refuses.
    pub(crate) async fn release_platform_task_before_delete(&mut self, session_id: &str) {
        self.platform.set_task_choice(session_id, None);
        if let Some(TaskSettlement::Sent { .. }) = self.platform.end_task_settlement(session_id) {
            if let Some(claim) = self.take_claim(session_id).await {
                self.platform
                    .set_task_settlement(session_id, TaskSettlement::Deleted(claim));
            }

            return;
        }
        // Without Sync, the claim goes with the row and nothing is sent.
        let Some(access) = self.platform.sync_access() else {
            return;
        };
        let claim = self.take_claim(session_id).await;
        let Some((task_ref, claim_id)) = claim.map(claim_parts) else {
            return;
        };
        send_release(
            &access,
            self.services.event_sender(),
            session_id.to_string(),
            task_ref,
            claim_id,
        );
    }

    /// Shows the platform tasks that hold `project_id`'s loaded sessions
    /// back, as a restart or a page load finds them.
    pub(crate) async fn show_waiting_platform_tasks(&mut self, project_id: i64) {
        let tasks = self
            .services
            .db()
            .platform_tasks()
            .load_waiting_platform_tasks(project_id)
            .await
            .unwrap_or_default();
        let now_ms = self.platform_sync_now_ms();
        for task in tasks {
            let (body, choice) = match task.state {
                PlatformTaskState::Conflict => (
                    TransientMessageBody::Plain(conflict_notice(
                        &ConflictView::from_task(&task),
                        now_ms,
                    )),
                    Some(PlatformTaskChoice::Conflict),
                ),
                PlatformTaskState::Interrupted => (
                    TransientMessageBody::Plain(INTERRUPTED.to_string()),
                    Some(PlatformTaskChoice::Interrupted),
                ),
                PlatformTaskState::Checking | PlatformTaskState::Resolved => {
                    (TransientMessageBody::Loading(CHECKING.to_string()), None)
                }
            };
            self.show_platform_task_notice(&task.session_id, body, choice);
        }
    }

    /// Lets the notice of an answered start leave with the next turn, once
    /// the turn it was shown for ended.
    pub(crate) fn settle_platform_task_notice(&mut self, session_id: &str) {
        let Some(session) = self.sessions.state_mut().session_mut_for_id(session_id) else {
            return;
        };
        let Some(message) = session
            .transient_messages
            .get(TransientMessageSlot::PlatformSync)
            .filter(|message| message.lifecycle == TransientMessageLifecycle::UntilResolved)
            .cloned()
        else {
            return;
        };
        session.transient_messages.upsert(TransientMessage {
            anchor: TransientMessageAnchor::AfterCompletedTurn,
            lifecycle: TransientMessageLifecycle::ClearOnNewTurn,
            turn_position: session.latest_user_prompt_position(),
            ..message
        });
        self.mark_dirty();
    }

    /// Returns active Sync credentials together with the held claim of
    /// `session_id`, if any. A session whose end is being settled reports
    /// nothing else about its task.
    async fn held_claim_access(
        &self,
        session_id: &str,
    ) -> Option<(SyncAccess, SyncTaskRef, ClaimId)> {
        if self.platform.task_settlement(session_id).is_some() {
            return None;
        }
        let access = self.platform.sync_access()?;
        let task = self
            .services
            .db()
            .platform_tasks()
            .load_platform_task(session_id)
            .await
            .ok()
            .flatten()?;
        let (task_ref, claim_id) = held_claim(&task, &access.platform_url)?;

        Some((access, task_ref, claim_id))
    }

    /// Records that `holder` already works on `task`, which the session
    /// `session_id` asked for, and asks the user what to do. `refusal` is
    /// why Sync refused to let the session take the task over, if it asked.
    async fn record_platform_task_conflict(
        &mut self,
        session_id: &str,
        holder: &SyncHolder,
        task: &SyncTask,
        refusal: Option<&str>,
    ) {
        let _ = self
            .services
            .db()
            .platform_tasks()
            .record_platform_task_conflict(
                session_id,
                PlatformTaskName {
                    milestone: task.milestone.as_ref(),
                    number: task.number,
                    project: &task.project,
                    task_context: None,
                    title: &task.title,
                    url: task.url.as_deref(),
                },
                holder.session.as_deref(),
                i64::try_from(holder.last_activity_at_ms / 1000).unwrap_or(i64::MAX),
            )
            .await;
        let notice = conflict_notice(
            &ConflictView {
                holder: holder.session.as_deref(),
                last_active_ms: Some(holder.last_activity_at_ms),
                milestone: task.milestone.as_ref(),
                number: task.number,
                refusal,
                title: &task.title,
                url: task.url.as_deref(),
            },
            self.platform_sync_now_ms(),
        );
        self.show_platform_task_notice(
            session_id,
            TransientMessageBody::Plain(notice),
            Some(PlatformTaskChoice::Conflict),
        );
    }

    /// Applies the answer to the start request of `session_id`, sent under
    /// `ticket`, unless the session was deleted or no longer waits, in
    /// which case a task it was given is released at once.
    ///
    /// The answer applies while the sign-in it was sent under lasts on the
    /// same platform, whether or not an account answer in between turned
    /// Sync off; a claim kept while Sync reads as off waits for Sync to be
    /// on again. An answer that arrives after its sign-in ended keeps no
    /// claim, and one whose task cannot be read is a failure: either way
    /// the session starts without a task.
    async fn apply_platform_task_start(
        &mut self,
        session_id: &str,
        result: Result<SyncStart, StartFailure>,
        ticket: SyncTicket,
    ) {
        let tasks = self.services.db().platform_tasks();
        let (task, is_waiting, result) = match tasks.load_platform_task(session_id).await {
            Ok(task) => {
                let is_waiting = task
                    .as_ref()
                    .is_some_and(|task| task.state == PlatformTaskState::Checking);

                (task, is_waiting, result)
            }
            Err(_) => (None, true, Err(StartFailure::Unreadable)),
        };
        let is_same_sign_in = |access: &SyncAccess| {
            access.ticket.sign_in == ticket.sign_in
                && task
                    .as_ref()
                    .is_none_or(|task| task.platform_url == access.platform_url)
        };
        let result = if self
            .platform
            .signed_in_access()
            .is_some_and(|access| is_same_sign_in(&access))
        {
            result
        } else {
            Err(StartFailure::SignedOut)
        };
        if !is_waiting {
            let access = self.platform.sync_access().filter(is_same_sign_in);
            if let (Ok(start), Some(access)) = (&result, access) {
                send_release(
                    &access,
                    self.services.event_sender(),
                    session_id.to_string(),
                    start.task.reference(),
                    start.claim_id.clone(),
                );
            }

            return;
        }
        let notice = match result {
            Ok(start) => {
                let task = &start.task;
                let _ = tasks
                    .hold_platform_task(
                        session_id,
                        PlatformTaskName {
                            milestone: task.milestone.as_ref(),
                            number: task.number,
                            project: &task.project,
                            task_context: task.context.as_ref(),
                            title: &task.title,
                            url: task.url.as_deref(),
                        },
                        start.claim_id.expose(),
                    )
                    .await;

                self.mark_sync_project_available(session_id, &task.project)
                    .await;
                if self.sessions.state().session_worktree_available(session_id) == Some(true) {
                    self.report_platform_task_branch(session_id).await;
                }

                held_notice(&start, self.platform_sync_now_ms())
            }
            Err(failure) => {
                let Some(notice) = self.failure_start_notice(session_id, failure, ticket).await
                else {
                    return;
                };
                let tasks = self.services.db().platform_tasks();
                let _ = tasks.resolve_platform_task(session_id).await;

                notice
            }
        };
        self.resume_platform_task_start(session_id).await;
        self.post_platform_task_notice(session_id, notice);
        self.settle_platform_tasks().await;
    }

    /// Returns the notice with which `session_id` starts without a task
    /// after `failure`, the answer to a request sent under `ticket`, or
    /// `None` when another session holds the work: the session then stays
    /// unstarted and shows that conflict.
    async fn failure_start_notice(
        &mut self,
        session_id: &str,
        failure: StartFailure,
        ticket: SyncTicket,
    ) -> Option<String> {
        let notice = match failure {
            StartFailure::Sync(SyncError::TaskInProgress { holder, task }) => {
                self.record_platform_task_conflict(session_id, &holder, &task, None)
                    .await;

                return None;
            }
            StartFailure::TakeoverRefused { held, reason } => {
                self.record_platform_task_conflict(
                    session_id,
                    &held.holder,
                    &held.task,
                    Some(&reason),
                )
                .await;

                return None;
            }
            StartFailure::NoRepository => NO_REPOSITORY.to_string(),
            StartFailure::SignedOut => SYNC_OFF.to_string(),
            StartFailure::Unreadable => UNREADABLE.to_string(),
            StartFailure::Sync(SyncError::SyncDisabled) => {
                self.platform.disable_sync(ticket);

                SYNC_DISABLED.to_string()
            }
            StartFailure::Sync(error @ SyncError::MilestoneRequired { .. }) => {
                format!("This session started without a task. {error}")
            }
            StartFailure::Sync(SyncError::HumanInputRequired { message, task }) => {
                human_input_required_notice(message.as_deref(), &task)
            }
            StartFailure::ProjectUnavailable { error, project } => {
                self.mark_sync_project_unavailable(session_id, &project)
                    .await;

                format!(
                    "This session started without a task. {error}\nThe Sync project chosen for \
                     this project is unavailable. Choose it again in the Platform tab."
                )
            }
            StartFailure::Sync(error) => {
                format!("This session started without a task on the platform's Sync: {error}")
            }
        };

        Some(notice)
    }

    /// Starts the session whose start waited for the platform's Sync, from
    /// the prompt its workspace preparation holds.
    ///
    /// A prompt the platform task kept moves there first, so its start
    /// runs once, as a saved prompt: a start that fails keeps the prompt
    /// and its images in workspace setup, which shows the error and
    /// retries it on `s`.
    async fn resume_platform_task_start(&mut self, session_id: &str) {
        let start_ref = self
            .sessions
            .session_for_id(session_id)
            .map_or_else(String::new, |session| session.base_branch.clone());
        let _ = self
            .services
            .db()
            .platform_tasks()
            .move_platform_task_prompt_to_preparation(session_id, &start_ref, None)
            .await;
        if let Err(error) = self.resume_prepared_platform_task_start(session_id).await {
            self.append_output_for_session(session_id, &TranscriptNotice::StartError.format(error))
                .await;
        }
    }

    /// Hands the prompt workspace preparation keeps to the session, and
    /// retries preparation a restart left failed with that prompt.
    async fn resume_prepared_platform_task_start(
        &mut self,
        session_id: &str,
    ) -> Result<(), AppError> {
        let saved_prompt_state = self
            .services
            .db()
            .sessions()
            .load_session_preparation(session_id)
            .await?
            .and_then(|preparation| preparation.prompt.map(|_| preparation.state));
        match saved_prompt_state {
            Some(SessionPreparationState::Failed) => {
                self.retry_workspace_preparation(session_id, "session.create")
                    .await
            }
            Some(_) => {
                self.dispatch_prepared_prompt(session_id).await;

                Ok(())
            }
            // A staged draft keeps its drafts in the session itself.
            None if self
                .sessions
                .session_for_id(session_id)
                .is_some_and(Session::is_draft_session) =>
            {
                self.start_staged_session(session_id).await
            }
            None => Ok(()),
        }
    }

    /// Sends the start request again as `answer` asks, or starts the
    /// session without a task when Sync is off now. Only a session that
    /// has not started, and was neither canceled nor deleted, answers.
    async fn answer_platform_task(&mut self, session_id: &str, answer: PlatformTaskAnswer) {
        let is_unstarted = self
            .sessions
            .session_for_id(session_id)
            .is_some_and(|session| session.status == Status::Draft);
        let tasks = self.services.db().platform_tasks();
        let task = tasks.load_platform_task(session_id).await.ok().flatten();
        let Some(task) = task.filter(|_| is_unstarted) else {
            return;
        };
        let mut not_duplicates = task.not_duplicates.clone();
        let takeover = match (answer, task.state, task.task_number) {
            (PlatformTaskAnswer::TakeOver, PlatformTaskState::Conflict, Some(number)) => {
                Some(number)
            }
            (PlatformTaskAnswer::SeparateWork, PlatformTaskState::Conflict, Some(number)) => {
                not_duplicates.push(number);

                None
            }
            (PlatformTaskAnswer::AskAgain, PlatformTaskState::Interrupted, _) => None,
            _ => return,
        };
        let Some(access) = self.platform.sync_access() else {
            self.start_without_platform_task(session_id, SYNC_OFF).await;

            return;
        };
        let project = self.session_sync_project(session_id).await;
        // A task number and a not-duplicate number belong to the project
        // that raised the conflict, so they never apply to another.
        let is_other_project = (takeover.is_some() || not_duplicates != task.not_duplicates)
            && task.task_project.as_deref() != project.as_deref();
        let Some(project) = project.filter(|_| !is_other_project) else {
            self.start_without_platform_task(session_id, NO_PROJECT)
                .await;

            return;
        };
        let takeover = takeover.map(|number| HeldWork::from_conflict(&task, &project, number));
        // The state was read in this same reducer turn, so the row still
        // waits on it.
        let _ = tasks
            .check_platform_task_again(session_id, &access.platform_url, &not_duplicates)
            .await;
        let request = self
            .start_request(
                session_id,
                project,
                task.title,
                task.brief,
                takeover,
                not_duplicates,
            )
            .await;
        self.send_platform_task_start(session_id, access, request);
    }

    /// Ends the wait of `session_id` for the platform's Sync: the session
    /// starts without a task and shows `notice`.
    async fn start_without_platform_task(&mut self, session_id: &str, notice: &str) {
        let _ = self
            .services
            .db()
            .platform_tasks()
            .resolve_platform_task(session_id)
            .await;
        self.resume_platform_task_start(session_id).await;
        self.post_platform_task_notice(session_id, notice.to_string());
    }

    /// Returns the key of the Sync project the project of `session_id`
    /// names; `None` means its sessions start no task.
    async fn session_sync_project(&self, session_id: &str) -> Option<String> {
        let project_id = self.session_project_id(session_id).await.ok()?;

        self.sync_project_of(project_id).await
    }

    /// Builds the start request of `session_id`, labelled with this
    /// Agentty's name, for the repository of the session's project.
    async fn start_request(
        &self,
        session_id: &str,
        project: String,
        title: String,
        brief: String,
        takeover: Option<HeldWork>,
        not_duplicates: Vec<u64>,
    ) -> StartRequest {
        StartRequest {
            brief,
            not_duplicates,
            project,
            // An unknown checkout reads as no `origin` remote, so no
            // request is sent.
            repository_dir: self
                .session_working_dir(session_id)
                .await
                .unwrap_or_default(),
            session: session_label(self.platform.instance_name(), session_id),
            takeover,
            title,
        }
    }

    /// Returns the checkout of `session_id`'s project, whose `origin`
    /// remote names the repository.
    ///
    /// # Errors
    /// Returns an error when the session's project cannot be loaded.
    async fn session_working_dir(&self, session_id: &str) -> Result<PathBuf, AppError> {
        let project_id = self.session_project_id(session_id).await?;

        self.project_working_dir(project_id).await
    }

    /// Shows that the start request of `session_id` runs and sends it in
    /// the background.
    fn send_platform_task_start(
        &mut self,
        session_id: &str,
        access: SyncAccess,
        request: StartRequest,
    ) {
        self.show_platform_task_notice(
            session_id,
            TransientMessageBody::Loading(CHECKING.to_string()),
            None,
        );
        let git_client = self.services.git_client();
        let event_tx = self.services.event_sender();
        let session_id = session_id.to_string();
        spawn::spawn_detached(async move {
            let result = start_platform_task(&access, git_client.as_ref(), request).await;
            let _ = event_tx.send(AppEvent::PlatformTaskUpdated {
                update: PlatformTaskUpdate::Started {
                    result: Box::new(result),
                    session_id,
                    ticket: access.ticket,
                },
            });
        });
    }

    /// Shows a notice that stays while the platform task holds `session_id`
    /// back, and the choice it offers.
    fn show_platform_task_notice(
        &mut self,
        session_id: &str,
        body: TransientMessageBody,
        choice: Option<PlatformTaskChoice>,
    ) {
        self.platform.set_task_choice(session_id, choice);
        if let Some(session) = self.sessions.state_mut().session_mut_for_id(session_id) {
            session.transient_messages.upsert(TransientMessage {
                anchor: TransientMessageAnchor::Tail,
                body,
                lifecycle: TransientMessageLifecycle::UntilResolved,
                slot: TransientMessageSlot::PlatformSync,
                turn_position: None,
            });
        }
        self.mark_dirty();
    }

    /// Shows `notice` about the answered platform task of `session_id`: in
    /// a running session it leaves with the next turn, and before the
    /// first turn it stays until that turn ends.
    fn post_platform_task_notice(&mut self, session_id: &str, notice: String) {
        self.platform.set_task_choice(session_id, None);
        if let Some(session) = self.sessions.state_mut().session_mut_for_id(session_id) {
            let turn_position = session.latest_user_prompt_position();
            let (anchor, lifecycle) = match (session.status, turn_position) {
                (Status::Draft, _) | (_, None) => (
                    TransientMessageAnchor::Tail,
                    TransientMessageLifecycle::UntilResolved,
                ),
                (Status::InProgress | Status::Queued, Some(_)) => (
                    TransientMessageAnchor::AfterActiveTurn,
                    TransientMessageLifecycle::ClearOnNewTurn,
                ),
                (_, Some(_)) => (
                    TransientMessageAnchor::AfterCompletedTurn,
                    TransientMessageLifecycle::ClearOnNewTurn,
                ),
            };
            session.transient_messages.upsert(TransientMessage {
                anchor,
                body: TransientMessageBody::Plain(notice),
                lifecycle,
                slot: TransientMessageSlot::PlatformSync,
                turn_position,
            });
        }
        self.mark_dirty();
    }

    /// Returns the current time in milliseconds since the Unix epoch.
    fn platform_sync_now_ms(&self) -> u64 {
        self.services
            .clock()
            .now_system_time()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            })
    }
}

/// Loads the held task's milestone and full Sync context when the session
/// holds a resolved task.
pub(crate) async fn load_task_context(
    db: &AppRepositories,
    session_id: &str,
) -> (Option<TaskMilestone>, Option<ag_contracts::TaskContext>) {
    let Ok(Some(task)) = db.platform_tasks().load_platform_task(session_id).await else {
        return (None, None);
    };
    if task.state != PlatformTaskState::Resolved {
        return (None, None);
    }

    (task.milestone, task.task_context)
}

/// Reads the repository of `request` and sends the start request; a
/// repository without an `origin` remote the platform accepts sends none.
async fn start_platform_task(
    access: &SyncAccess,
    git_client: &dyn GitClient,
    request: StartRequest,
) -> Result<SyncStart, StartFailure> {
    let remote = git_client.repo_url(request.repository_dir).await.ok();
    let repository = remote
        .as_deref()
        .and_then(sync_repository)
        .ok_or(StartFailure::NoRepository)?;
    let work = SyncWork {
        brief: request.brief,
        not_duplicates: request.not_duplicates,
        project: request.project,
        repository,
        session: request.session,
        takeover: request.takeover.as_ref().map(|held| held.task.number),
        task_number: None,
        title: request.title,
    };

    access
        .client
        .start_sync_work(&access.token, &work)
        .await
        .map_err(|error| start_failure(error, work.project, request.takeover))
}

/// Returns the failure of a start that `error` answered, which named the Sync
/// project `project` and asked to take `takeover` over, if any.
fn start_failure(error: SyncError, project: String, takeover: Option<HeldWork>) -> StartFailure {
    let refused = takeover.and_then(|held| Some((held, error.takeover_refusal()?)));
    match (error, refused) {
        // The answer names who holds the task now.
        (SyncError::TaskInProgress { holder, task }, Some((_, reason))) => {
            StartFailure::TakeoverRefused {
                held: HeldWork { holder, task },
                reason,
            }
        }
        (_, Some((held, reason))) => StartFailure::TakeoverRefused { held, reason },
        (error @ SyncError::ProjectUnavailable { .. }, None) => {
            StartFailure::ProjectUnavailable { error, project }
        }
        (error, None) => StartFailure::Sync(error),
    }
}

/// Formats a user-facing notice when a Sync task cannot be claimed because it
/// requires owner human input first.
pub(crate) fn human_input_required_notice(message: Option<&str>, task: &SyncTask) -> String {
    let reason = message.map_or_else(
        || {
            format!(
                "Task #{} requires a person's input before starting.",
                task.number
            )
        },
        str::to_string,
    );
    match task.url.as_deref() {
        Some(url) => format!("{reason}\n\nAnswer it on Sync: {url}"),
        None => reason,
    }
}

/// How the end of a session settles the Sync task it holds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SettlementKind {
    /// Finishes the task of a merged or done session, its criteria
    /// unconfirmed.
    Finish,
    /// Releases the task of a canceled session.
    Release,
    /// Releases the closing check of a session that ended without its agent
    /// finishing it, and tells the user that the milestone stays open.
    ReleaseClosingCheck,
}

impl SettlementKind {
    /// Returns how the end of the session holding `task` settles it.
    fn of(task: &SettledPlatformTask) -> Self {
        if task.status == Status::Canceled.to_string() {
            Self::Release
        } else if is_closing_check(task.task_title.as_deref(), task.milestone_number) {
            Self::ReleaseClosingCheck
        } else {
            Self::Finish
        }
    }

    /// Returns what Sync does with the task once it accepts.
    fn outcome(self) -> &'static str {
        match self {
            Self::Finish => "finished",
            Self::Release | Self::ReleaseClosingCheck => "released",
        }
    }
}

/// Finishes or releases `task`, which an ended session holds, in the
/// background and reports the answer. `confirmed` are the changed answers the
/// user confirmed that the work follows, none unless the user just did.
fn send_settlement(
    access: &SyncAccess,
    event_tx: tokio::sync::mpsc::UnboundedSender<AppEvent>,
    task: SettledPlatformTask,
    confirmed: Vec<ChangedAnswer>,
) {
    let client = Arc::clone(&access.client);
    let ticket = access.ticket;
    let token = access.token.clone();
    spawn::spawn_detached(async move {
        let kind = SettlementKind::of(&task);
        let (task_ref, claim_id) = claim_parts(task.claim);
        let result = match kind {
            SettlementKind::Finish => {
                let summary = finish_summary(task.title.as_deref());
                let finish = |work_follows_change| {
                    client.finish_sync_task(
                        &token,
                        &task_ref,
                        &claim_id,
                        &summary,
                        task.review_request_url.clone(),
                        work_follows_change,
                    )
                };
                // Sync's flag covers every answer recorded until it arrives,
                // so it goes out only right after Sync named the ones the
                // user confirmed. One recorded between the two requests is
                // covered unseen.
                match finish(false).await {
                    Err(SyncError::DecisionChanged { answers, .. }) if answers == confirmed => {
                        finish(true).await
                    }
                    answered => answered,
                }
            }
            SettlementKind::Release | SettlementKind::ReleaseClosingCheck => {
                client.release_sync_task(&token, &task_ref, &claim_id).await
            }
        };
        let update = PlatformTaskUpdate::Settled {
            kind,
            number: task_ref.number,
            result,
            session_id: task.session_id,
            ticket,
        };
        let _ = event_tx.send(AppEvent::PlatformTaskUpdated { update });
    });
}

/// Releases, in the background, a task whose claim no row keeps: the one of
/// a deleted session, or one given to a session that no longer waits.
fn send_release(
    access: &SyncAccess,
    event_tx: tokio::sync::mpsc::UnboundedSender<AppEvent>,
    session_id: String,
    task_ref: SyncTaskRef,
    claim_id: ClaimId,
) {
    let client = Arc::clone(&access.client);
    let ticket = access.ticket;
    let token = access.token.clone();
    spawn::spawn_detached(async move {
        let result = client.release_sync_task(&token, &task_ref, &claim_id).await;
        if let Some(update) = failure_update(&session_id, ticket, result) {
            let _ = event_tx.send(AppEvent::PlatformTaskUpdated { update });
        }
    });
}

/// Returns the notice of an ended session whose settlement, of kind `kind`,
/// of task `number` did not go through: Sync's reason, where to answer a
/// question that is missing, what happens next, and how to give up a task that
/// Sync never lets the session finish.
fn refused_settlement_notice(kind: SettlementKind, number: u64, error: &SyncError) -> String {
    if let SyncError::DecisionChanged { answers, task } = error {
        return changed_decision_notice(number, answers, task.url.as_deref());
    }
    let mut notice = format!(
        "Task #{number} could not be {} on the platform's Sync: {error}",
        kind.outcome()
    );
    if let SyncError::HumanInputRequired { task, .. } = error
        && let Some(url) = &task.url
    {
        let _ = write!(notice, "\nAnswer it on Sync: {url}");
    }
    notice.push_str(
        "\nThis session still holds the task. Agentty asks again when it next checks your \
         account, as each launch does.",
    );
    if kind == SettlementKind::Finish {
        notice.push_str(" To give the task back instead, delete the session.");
    }

    notice
}

/// Returns the notice of an ended session whose task `number`, with the page
/// `url`, waits until the user confirms that the work follows `answers`, which
/// a person gave in place of an agent's decisions.
fn changed_decision_notice(number: u64, answers: &[ChangedAnswer], url: Option<&str>) -> String {
    let mut notice = format!(
        "Task #{number} is not finished on the platform's Sync yet: a person changed what an \
         agent decided on it."
    );
    for changed in answers {
        let _ = write!(
            notice,
            "\n- {}\n  New answer: {}",
            changed.question, changed.answer
        );
    }
    if let Some(url) = url {
        let _ = write!(notice, "\nRead it on Sync: {url}");
    }
    notice.push_str(
        "\nIf this session's work follows every answer, press y to confirm that and finish the \
         task. If it does not, delete the session, which gives the task back.",
    );

    notice
}

/// Returns the update a failed request about a held task, sent under
/// `ticket`, reports: a lost claim or closed task, or Sync turned off;
/// other failures are dropped, since no such request is repeated.
fn failure_update(
    session_id: &str,
    ticket: SyncTicket,
    result: Result<(), SyncError>,
) -> Option<PlatformTaskUpdate> {
    match result {
        Err(error @ (SyncError::ClaimLost | SyncError::TaskClosed)) => {
            Some(PlatformTaskUpdate::Lost {
                error,
                session_id: session_id.to_string(),
            })
        }
        Err(SyncError::SyncDisabled) => Some(PlatformTaskUpdate::Disabled { ticket }),
        Ok(()) | Err(_) => None,
    }
}

/// Returns the task and claim `task` holds, when the platform at
/// `platform_url` issued it.
fn held_claim(task: &PlatformTaskRow, platform_url: &str) -> Option<(SyncTaskRef, ClaimId)> {
    let (Some(claim_id), Some(project), Some(number), true) = (
        &task.claim_id,
        &task.task_project,
        task.task_number,
        task.platform_url == platform_url,
    ) else {
        return None;
    };

    Some((
        SyncTaskRef {
            number,
            project: project.clone(),
        },
        ClaimId::new(claim_id.clone()),
    ))
}

/// Returns the task and claim `claim` names.
fn claim_parts(claim: PlatformTaskClaim) -> (SyncTaskRef, ClaimId) {
    (
        SyncTaskRef {
            number: claim.task_number,
            project: claim.task_project,
        },
        ClaimId::new(claim.claim_id),
    )
}

/// Returns the notice of a session that holds the task `start` answered,
/// with the repository's other work in progress, as of `now_ms`.
fn held_notice(start: &SyncStart, now_ms: u64) -> String {
    let task = &start.task;
    let mut notice = if start.created {
        format!(
            "The platform's Sync recorded this session's work as task #{}: {}",
            task.number, task.title
        )
    } else {
        format!(
            "The platform's Sync gave this session the open task #{}: {}",
            task.number, task.title
        )
    };
    if let Some(milestone) = &task.milestone {
        notice.push('\n');
        notice.push_str(&milestone_line(milestone.number, &milestone.title));
    }
    if let Some(url) = &task.url {
        notice.push('\n');
        notice.push_str(url);
    }
    if !start.in_progress.is_empty() {
        notice.push_str("\n\nOther work in progress in this repository:");
        for work in &start.in_progress {
            let _ = write!(
                notice,
                "\n- #{} {}, held by {}, active {}",
                work.number,
                work.title,
                work.session.as_deref().unwrap_or(UNLABELLED_HOLDER),
                last_active_text(now_ms, work.last_activity_at_ms)
            );
        }
    }

    notice
}

/// What a conflict notice names: the task and the session holding it.
struct ConflictView<'a> {
    /// Label of the holding session, when it has one.
    holder: Option<&'a str>,
    /// Last activity of the holding session, in milliseconds since the
    /// Unix epoch, when known.
    last_active_ms: Option<u64>,
    /// Milestone the task belongs to, when the platform named one.
    milestone: Option<&'a TaskMilestone>,
    /// Task number.
    number: u64,
    /// Why Sync refused to let this session take the task over, when it
    /// just did.
    refusal: Option<&'a str>,
    /// Task title.
    title: &'a str,
    /// Task page on the platform, when it is one of the platform's pages.
    url: Option<&'a str>,
}

impl<'a> ConflictView<'a> {
    /// Returns what the conflict `task` records.
    fn from_task(task: &'a PlatformTaskRow) -> Self {
        Self {
            holder: task.holder_session.as_deref(),
            last_active_ms: task
                .holder_last_active_at
                .and_then(|seconds| u64::try_from(seconds).ok())
                .map(|seconds| seconds.saturating_mul(1000)),
            milestone: task.milestone.as_ref(),
            number: task.task_number.unwrap_or_default(),
            refusal: None,
            title: task.task_title.as_deref().unwrap_or_default(),
            url: task.task_url.as_deref(),
        }
    }
}

/// Returns the notice of a session another session's task holds back, as
/// of `now_ms`.
fn conflict_notice(conflict: &ConflictView<'_>, now_ms: u64) -> String {
    let number = conflict.number;
    let title = conflict.title;
    let holder = conflict.holder.unwrap_or(UNLABELLED_HOLDER);
    let last_active = conflict.last_active_ms.map_or_else(
        || "at an unknown time".to_string(),
        |at_ms| last_active_text(now_ms, at_ms),
    );
    let milestone = conflict.milestone.map_or_else(String::new, |milestone| {
        format!("\n{}", milestone_line(milestone.number, &milestone.title))
    });
    let url = conflict
        .url
        .map_or_else(String::new, |url| format!("\n{url}"));

    let (reason, held_by, choices) = match conflict.refusal {
        // The holder may have let go since the conflict was recorded.
        Some(refusal) => (
            format!(
                "The platform's Sync did not let this session take task #{number} over, so it has \
                 not started: {refusal}"
            ),
            "Last known holder:",
            "Press n to start this as separate work, or t to ask again once Sync allows the \
             takeover.",
        ),
        None => (
            "Another session already works on this on the platform's Sync, so this session has \
             not started."
                .to_string(),
            "Held by",
            "Press t to take the task over, which ends the other session's claim, or n to start \
             this as separate work.",
        ),
    };

    format!(
        "{reason}\nTask #{number}: {title}{milestone}\n{held_by} {holder}, last active \
         {last_active}{url}\n\n{choices} Your saved prompt is retained."
    )
}

#[cfg(test)]
#[path = "platform_sync_test.rs"]
mod tests;
