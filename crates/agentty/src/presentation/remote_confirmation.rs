//! The prompt that asks the user to confirm where a project's sessions
//! publish: which addresses it shows, what it offers, and what its keys do.

use ag_git::RemoteAddresses;
use crossterm::event::{KeyCode, KeyEvent};

use crate::domain::session::SessionId;

/// What the user decides with the addresses the prompt shows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RemoteChoice {
    /// Confirm the addresses the session recorded, for this session and as
    /// the project's remote.
    UseShown,
    /// Take the remote the user confirmed for the project.
    KeepProject,
}

/// The action the prompt blocked, which goes on once the user confirms.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum RemoteConfirmedAction {
    /// Merge the session's review request on its forge.
    MergeReviewRequest {
        /// Whether the merge bypasses branch protections.
        bypass: bool,
    },
    /// Publish the session's review request.
    PublishReviewRequest {
        /// Whether the session branch is pushed already.
        is_branch_pushed: bool,
        /// The remote branch name the user entered.
        remote_branch_name: Option<String>,
    },
    /// Push the session branch.
    Push {
        /// The remote branch name the user entered.
        remote_branch_name: Option<String>,
    },
    /// Sync the session branch with its base, which fetches the base from the
    /// remote.
    Sync,
}

/// What the user can do in the prompt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RemoteOption {
    /// The choice the option makes, or `None` for cancel.
    pub(crate) choice: Option<RemoteChoice>,
    /// The key that picks the option.
    pub(crate) key: char,
    /// The words on the option.
    pub(crate) label: &'static str,
}

/// What a key did in the prompt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RemoteConfirmationDecision {
    /// The user cancelled.
    Cancel,
    /// The user made a choice.
    Choose(RemoteChoice),
    /// The prompt stays open.
    Stay,
}

/// The addresses a session wants to publish to, the project's confirmed
/// remote when there is one, and the action the prompt holds back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteConfirmation {
    /// Whether the session may take the project's remote: it published
    /// nothing, so nothing of it is tied to the addresses it holds.
    pub(crate) can_keep_project: bool,
    /// The remote the user confirmed for the project.
    pub(crate) project: Option<RemoteAddresses>,
    /// The session whose remote is confirmed.
    pub(crate) session_id: SessionId,
    /// The addresses the session recorded, when it recorded any: a session
    /// from before the record has none.
    pub(crate) shown: Option<RemoteAddresses>,
    /// The action that continues once the user confirms.
    pub(crate) then: RemoteConfirmedAction,
    /// The option the prompt focuses, which starts on cancel.
    focus: usize,
}

impl RemoteConfirmation {
    /// Builds the prompt for `session_id`, focused on cancel.
    pub(crate) fn new(
        session_id: SessionId,
        (shown, project): (Option<RemoteAddresses>, Option<RemoteAddresses>),
        can_keep_project: bool,
        then: RemoteConfirmedAction,
    ) -> Self {
        let mut confirmation = Self {
            can_keep_project,
            project,
            session_id,
            shown,
            then,
            focus: 0,
        };
        confirmation.focus = confirmation.options().len() - 1;

        confirmation
    }

    /// The index of the focused option.
    pub(crate) fn focus(&self) -> usize {
        self.focus
    }

    /// The options in the order they are shown, ending with cancel.
    pub(crate) fn options(&self) -> Vec<RemoteOption> {
        let cancel = RemoteOption {
            choice: None,
            key: 'n',
            label: "Cancel",
        };
        match (&self.shown, &self.project) {
            (Some(_), project) => {
                let mut options = vec![RemoteOption {
                    choice: Some(RemoteChoice::UseShown),
                    key: 'y',
                    label: if project.is_some() {
                        "Use for project"
                    } else {
                        "Use"
                    },
                }];
                if project.is_some() && self.can_keep_project {
                    options.push(RemoteOption {
                        choice: Some(RemoteChoice::KeepProject),
                        key: 'k',
                        label: "Keep project's",
                    });
                }
                options.push(cancel);

                options
            }
            (None, _) => vec![
                RemoteOption {
                    choice: Some(RemoteChoice::KeepProject),
                    key: 'y',
                    label: "Use project's",
                },
                cancel,
            ],
        }
    }

    /// Applies one key: a letter picks its option, `Esc` cancels, the arrows
    /// and `Tab` move the focus, and `Enter` picks the focused option.
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> RemoteConfirmationDecision {
        let options = self.options();
        let picked = |option: Option<&RemoteOption>| {
            option.map_or(RemoteConfirmationDecision::Stay, |option| {
                option
                    .choice
                    .map_or(RemoteConfirmationDecision::Cancel, |choice| {
                        RemoteConfirmationDecision::Choose(choice)
                    })
            })
        };
        match key.code {
            KeyCode::Esc => RemoteConfirmationDecision::Cancel,
            KeyCode::Enter => picked(options.get(self.focus)),
            KeyCode::Char(character) => picked(
                options
                    .iter()
                    .find(|option| option.key == character.to_ascii_lowercase()),
            ),
            KeyCode::Tab | KeyCode::Right => {
                self.focus = (self.focus + 1) % options.len();

                RemoteConfirmationDecision::Stay
            }
            KeyCode::BackTab | KeyCode::Left => {
                self.focus = (self.focus + options.len() - 1) % options.len();

                RemoteConfirmationDecision::Stay
            }
            _ => RemoteConfirmationDecision::Stay,
        }
    }
}

#[cfg(test)]
#[path = "remote_confirmation_test.rs"]
mod tests;
