//! The user's confirmation of the remote a project's sessions publish to.
//!
//! An agent working in a session can rewrite the repository's `origin`, and
//! the next session of the project records whatever `origin` then names. So a
//! session records its addresses unconfirmed, unless they equal the remote
//! the user confirmed for the project, and pushes to or fetches from nothing
//! until the user confirms them. A foreground action that needs the remote
//! asks here; background readers and callers without a terminal never ask,
//! and refuse.

use ag_git::RemoteAddresses;

use crate::app::node_pull_request::{SessionRemoteRecord, session_remote_record};
use crate::app::session::unix_timestamp_from_system_time;
use crate::app::{App, SessionError};
use crate::domain::session::{PublishBranchAction, SessionId};
use crate::domain::transcript_notice::TranscriptNotice;
use crate::infra::db::{AppRepositories, SessionRemote};
use crate::presentation::app_mode::{AppMode, ConfirmationViewMode};
use crate::presentation::remote_confirmation::{
    RemoteChoice, RemoteConfirmation, RemoteConfirmationDecision, RemoteConfirmedAction,
};

/// The refusal for a caller that cannot ask the user, such as a paired
/// device or `agentty run`.
pub(crate) const CONFIRM_ON_THE_HOST: &str =
    "Confirm this project's remote in Agentty on the host first";

/// What a prompt that opens again says first: the remote changed while the
/// earlier prompt was open, and nothing was confirmed.
const CHANGED_NOTICE: &str = "The remote changed while the question was open; nothing was \
                              confirmed. These are the current addresses.";

/// What the host has to ask the user before the session publishes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct RemoteQuestion {
    /// Whether the session may take the project's remote: it published
    /// nothing.
    pub(crate) can_keep_project: bool,
    /// The remote the user confirmed for the project, when they did.
    pub(crate) project: Option<RemoteAddresses>,
    /// The addresses the session recorded, when it recorded any.
    pub(crate) shown: Option<RemoteAddresses>,
}

/// Reads what the host has to ask the user before `session_id` publishes, or
/// `None` when nothing is to ask: its remote is confirmed, the addresses it
/// recorded equal the project's confirmed remote (which then confirms it),
/// or neither the session nor the project holds anything to offer, and the
/// publish path refuses in its own words.
///
/// # Errors
/// Returns an error when the store cannot be read or written.
pub(crate) async fn remote_question(
    db: &AppRepositories,
    session_id: &str,
    confirmed_at: i64,
) -> Result<Option<RemoteQuestion>, SessionError> {
    let shown = match session_remote_record(db, session_id).await? {
        SessionRemoteRecord::Unconfirmed(shown) => Some(shown),
        SessionRemoteRecord::Unrecorded => None,
        SessionRemoteRecord::Recorded(_) | SessionRemoteRecord::Unavailable(_) => {
            return Ok(None);
        }
    };
    let sessions = db.sessions();
    let Some(project_id) = sessions.load_session_project_id(session_id).await? else {
        return Ok(None);
    };
    let project = db
        .projects()
        .load_project_remote(project_id)
        .await?
        .map(|row| RemoteAddresses {
            fetch_url: row.remote.fetch_url,
            push_urls: row.remote.push_urls,
        });
    if let (Some(shown), Some(project)) = (&shown, &project)
        && shown == project
    {
        sessions
            .confirm_session_remote(session_id, &stored_addresses(shown), confirmed_at)
            .await?;

        return Ok(None);
    }
    let can_keep_project =
        project.is_some() && !sessions.session_has_published_work(session_id).await?;
    if shown.is_none() && !can_keep_project {
        return Ok(None);
    }

    Ok(Some(RemoteQuestion {
        can_keep_project,
        project,
        shown,
    }))
}

/// Applies the user's `choice` for `session_id` against what the prompt
/// showed: the confirmation holds only while the session's addresses and the
/// project's remote are still the ones shown. Returns whether it held;
/// when it did not, nothing was confirmed.
///
/// # Errors
/// Returns an error when the store cannot be written.
pub(crate) async fn confirm_remote(
    db: &AppRepositories,
    session_id: &str,
    question: &RemoteQuestion,
    (choice, confirmed_at): (RemoteChoice, i64),
) -> Result<bool, SessionError> {
    let sessions = db.sessions();

    Ok(match (choice, &question.shown, &question.project) {
        (RemoteChoice::UseShown, Some(shown), project) => {
            sessions
                .confirm_project_remote(
                    session_id,
                    (
                        &stored_addresses(shown),
                        project.as_ref().map(stored_addresses).as_ref(),
                    ),
                    confirmed_at,
                )
                .await?
        }
        (RemoteChoice::KeepProject, shown, Some(project)) if question.can_keep_project => {
            let shown = shown.as_ref().map(stored_addresses);
            sessions
                .adopt_project_remote(
                    session_id,
                    (shown.as_ref(), &stored_addresses(project)),
                    confirmed_at,
                )
                .await?
        }
        _ => false,
    })
}

/// The refusal for a confirmation whose addresses changed since the prompt
/// showed them.
pub(crate) fn changed_while_open() -> SessionError {
    SessionError::Workflow(
        "The remote changed while the question was open; nothing was confirmed. Start the action \
         again to see its addresses."
            .to_string(),
    )
}

/// `remote` as the store keeps it.
pub(crate) fn stored_addresses(remote: &RemoteAddresses) -> SessionRemote {
    SessionRemote {
        fetch_url: remote.fetch_url.clone(),
        push_urls: remote.push_urls.clone(),
    }
}

impl App {
    /// Returns whether the foreground action `then` of `session_id` may go on
    /// now. When the session's remote needs the user's confirmation, this opens
    /// the prompt over `restore_view`, which runs `then` once the user
    /// confirms, and returns `false`. A read that fails lets the action go on:
    /// its own remote read then refuses with the reason.
    pub(crate) async fn confirm_remote_before(
        &mut self,
        restore_view: &ConfirmationViewMode,
        session_id: &str,
        then: RemoteConfirmedAction,
    ) -> bool {
        let confirmed_at = self.remote_confirmation_time();
        let Ok(Some(question)) =
            remote_question(self.services.db(), session_id, confirmed_at).await
        else {
            return true;
        };
        self.mode = AppMode::RemoteConfirmation {
            confirmation: Box::new(RemoteConfirmation::new(
                SessionId::from(session_id),
                (question.shown, question.project),
                question.can_keep_project,
                then,
            )),
            restore_view: restore_view.clone(),
        };

        false
    }

    /// Returns whether a caller that cannot ask the user must be refused
    /// publishing for `session_id` until the user confirms its remote on the
    /// host.
    pub(crate) async fn remote_needs_confirmation(&self, session_id: &str) -> bool {
        let confirmed_at = self.remote_confirmation_time();

        matches!(
            remote_question(self.services.db(), session_id, confirmed_at).await,
            Ok(Some(_))
        )
    }

    /// Applies the decision a key made in the open remote prompt: a choice
    /// confirms what the prompt showed and goes on with the action it held
    /// back, cancel drops the action, and anything else keeps the prompt open.
    pub(crate) async fn apply_remote_confirmation_decision(
        &mut self,
        decision: RemoteConfirmationDecision,
        confirmation: Box<RemoteConfirmation>,
        restore_view: ConfirmationViewMode,
    ) {
        let choice = match decision {
            RemoteConfirmationDecision::Stay => {
                self.mode = AppMode::RemoteConfirmation {
                    confirmation,
                    restore_view,
                };

                return;
            }
            RemoteConfirmationDecision::Cancel => {
                self.mode = restore_view.into_view_mode();

                return;
            }
            RemoteConfirmationDecision::Choose(choice) => choice,
        };
        let session_id = confirmation.session_id.to_string();
        let question = RemoteQuestion {
            can_keep_project: confirmation.can_keep_project,
            project: confirmation.project.clone(),
            shown: confirmation.shown.clone(),
        };
        let confirmed_at = self.remote_confirmation_time();
        let confirmed = confirm_remote(
            self.services.db(),
            &session_id,
            &question,
            (choice, confirmed_at),
        )
        .await;
        match confirmed {
            Ok(true) => {}
            Ok(false) => {
                self.ask_again_after_remote_changed(restore_view, confirmation)
                    .await;

                return;
            }
            Err(error) => {
                self.show_remote_not_confirmed(restore_view, error.to_string());

                return;
            }
        }
        self.mode = restore_view.clone().into_view_mode();
        self.resume_after_remote_confirmation(restore_view, &session_id, confirmation.then)
            .await;
    }

    /// Opens the prompt again with the addresses the store holds now, after a
    /// choice found that they are not the ones the prompt showed, keeping the
    /// action it holds back. When nothing is left to ask, the action goes on if
    /// the session is confirmed for the addresses the prompt showed, as when
    /// another terminal confirmed them; otherwise this says why nothing was
    /// confirmed.
    async fn ask_again_after_remote_changed(
        &mut self,
        restore_view: ConfirmationViewMode,
        confirmation: Box<RemoteConfirmation>,
    ) {
        let confirmed_at = self.remote_confirmation_time();
        let session_id = confirmation.session_id.to_string();
        let question = match remote_question(self.services.db(), &session_id, confirmed_at).await {
            Ok(Some(question)) => question,
            Ok(None) => {
                let record = session_remote_record(self.services.db(), &session_id).await;
                if matches!(record, Ok(SessionRemoteRecord::Recorded(ref confirmed))
                    if Some(confirmed) == confirmation.shown.as_ref())
                {
                    self.mode = restore_view.clone().into_view_mode();
                    self.resume_after_remote_confirmation(
                        restore_view,
                        &session_id,
                        confirmation.then,
                    )
                    .await;
                } else {
                    self.show_remote_not_confirmed(restore_view, changed_while_open().to_string());
                }

                return;
            }
            Err(error) => {
                self.show_remote_not_confirmed(restore_view, error.to_string());

                return;
            }
        };
        self.mode = AppMode::RemoteConfirmation {
            confirmation: Box::new(
                RemoteConfirmation::new(
                    confirmation.session_id.clone(),
                    (question.shown, question.project),
                    question.can_keep_project,
                    confirmation.then.clone(),
                )
                .with_notice(CHANGED_NOTICE),
            ),
            restore_view,
        };
    }

    /// Says why nothing was confirmed.
    fn show_remote_not_confirmed(&mut self, restore_view: ConfirmationViewMode, message: String) {
        self.mode = AppMode::ViewInfoPopup {
            is_loading: false,
            loading_label: String::new(),
            message,
            restore_view,
            title: "Remote not confirmed".to_string(),
        };
    }

    /// Goes on with the action the prompt held back for `session_id`.
    async fn resume_after_remote_confirmation(
        &mut self,
        restore_view: ConfirmationViewMode,
        session_id: &str,
        then: RemoteConfirmedAction,
    ) {
        match then {
            RemoteConfirmedAction::MergeReviewRequest { bypass } => {
                self.merge_review_request_reporting_rejection(&SessionId::from(session_id), bypass)
                    .await;
            }
            RemoteConfirmedAction::PublishReviewRequest {
                is_branch_pushed,
                remote_branch_name,
            } => {
                self.submit_review_request_publish(
                    restore_view,
                    remote_branch_name,
                    is_branch_pushed,
                )
                .await;
            }
            RemoteConfirmedAction::Push { remote_branch_name } => {
                self.start_publish_branch_action(
                    restore_view,
                    session_id,
                    PublishBranchAction::Push,
                    remote_branch_name,
                )
                .await;
            }
            RemoteConfirmedAction::Sync => {
                self.rebase_session_reporting_rejection(session_id).await;
            }
        }
    }

    /// Starts the merge of `session_id`'s pull request, bypassing branch
    /// protections only when `bypass`; a refusal lands in the session's
    /// transcript.
    pub(crate) async fn merge_review_request_reporting_rejection(
        &mut self,
        session_id: &SessionId,
        bypass: bool,
    ) {
        if let Err(error) = self
            .admit_review_request_merge(session_id.clone(), bypass)
            .await
        {
            self.append_output_for_session(session_id, &TranscriptNotice::MergeError.format(error))
                .await;
        }
    }

    /// Starts or queues the sync of `session_id`'s branch, first asking the
    /// user to confirm its remote when the sync fetches its base from there:
    /// the branch was published before.
    pub(crate) async fn rebase_session_confirming_remote(
        &mut self,
        restore_view: ConfirmationViewMode,
        session_id: &str,
    ) {
        let fetches_base = self
            .sessions
            .session_for_id(session_id)
            .is_some_and(|session| session.published_upstream_ref.is_some());
        if fetches_base
            && !self
                .confirm_remote_before(&restore_view, session_id, RemoteConfirmedAction::Sync)
                .await
        {
            return;
        }

        self.rebase_session_reporting_rejection(session_id).await;
    }

    /// The Unix time the user's confirmation is stamped with.
    pub(in crate::app) fn remote_confirmation_time(&self) -> i64 {
        unix_timestamp_from_system_time(self.services.clock().now_system_time())
    }
}

#[cfg(test)]
#[path = "remote_confirmation_test.rs"]
mod tests;
