//! The prompt that asks the user to confirm where a project's sessions
//! publish: which addresses it shows, what it offers, and what its keys do.

use std::sync::atomic::{AtomicBool, Ordering};

use ag_git::RemoteAddresses;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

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

/// Whether a frame showed the whole prompt, set while drawing from a shared
/// reference.
#[derive(Debug, Default)]
pub(super) struct SeenInFull(pub(super) AtomicBool);

impl Clone for SeenInFull {
    fn clone(&self) -> Self {
        Self(AtomicBool::new(self.0.load(Ordering::Relaxed)))
    }
}

impl PartialEq for SeenInFull {
    fn eq(&self, other: &Self) -> bool {
        self.0.load(Ordering::Relaxed) == other.0.load(Ordering::Relaxed)
    }
}

impl Eq for SeenInFull {}

/// The addresses a session wants to publish to, or the project's checkout to
/// sync with, the project's confirmed remote when there is one, and the
/// choices and keys the prompt offers.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemotePrompt {
    /// Whether the project's confirmed remote may be taken instead: for a
    /// session, when it published nothing, so nothing of it is tied to the
    /// addresses it holds.
    pub(crate) can_keep_project: bool,
    /// Whether the prompt is about the project's own checkout, not a
    /// session.
    pub(crate) is_for_project: bool,
    /// What the prompt says first, when it opens again because the remote
    /// changed while an earlier prompt was open.
    pub(crate) notice: Option<&'static str>,
    /// The remote the user confirmed for the project.
    pub(crate) project: Option<RemoteAddresses>,
    /// The addresses the session or the project's checkout holds, when it
    /// holds any: a session from before the record has none, and a checkout
    /// may have lost its `origin`.
    pub(crate) shown: Option<RemoteAddresses>,
    /// The option the prompt focuses, which starts on cancel.
    focus: usize,
    /// Whether the last frame showed every address and every option. Only
    /// cancel works until one did, so nothing is confirmed unseen, and a key
    /// typed ahead of the first frame confirms nothing.
    fully_shown: SeenInFull,
}

/// The prompt of a session whose remote is to confirm, and the action it
/// holds back.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RemoteConfirmation {
    /// The session whose remote is confirmed.
    pub(crate) session_id: SessionId,
    /// The action that continues once the user confirms.
    pub(crate) then: RemoteConfirmedAction,
    /// The choices and keys of the prompt.
    prompt: RemotePrompt,
}

impl RemoteConfirmation {
    /// Builds the prompt for `session_id`, focused on cancel.
    pub(crate) fn new(
        session_id: SessionId,
        addresses: (Option<RemoteAddresses>, Option<RemoteAddresses>),
        can_keep_project: bool,
        then: RemoteConfirmedAction,
    ) -> Self {
        Self {
            prompt: RemotePrompt::new(addresses, can_keep_project, false),
            session_id,
            then,
        }
    }

    /// Has the prompt open with `notice` before its addresses.
    pub(crate) fn with_notice(mut self, notice: &'static str) -> Self {
        self.prompt.notice = Some(notice);

        self
    }
}

impl std::ops::Deref for RemoteConfirmation {
    type Target = RemotePrompt;

    fn deref(&self) -> &RemotePrompt {
        &self.prompt
    }
}

impl std::ops::DerefMut for RemoteConfirmation {
    fn deref_mut(&mut self) -> &mut RemotePrompt {
        &mut self.prompt
    }
}

impl RemotePrompt {
    /// Builds the prompt for the sync of the project's own checkout, focused
    /// on cancel, which offers the project's confirmed remote whenever it has
    /// one.
    pub(crate) fn for_project(
        addresses: (Option<RemoteAddresses>, Option<RemoteAddresses>),
    ) -> Self {
        let can_keep_project = addresses.1.is_some();

        Self::new(addresses, can_keep_project, true)
    }

    /// Builds the prompt, focused on cancel.
    fn new(
        (shown, project): (Option<RemoteAddresses>, Option<RemoteAddresses>),
        can_keep_project: bool,
        is_for_project: bool,
    ) -> Self {
        let mut prompt = Self {
            can_keep_project,
            is_for_project,
            notice: None,
            project,
            shown,
            focus: 0,
            fully_shown: SeenInFull::default(),
        };
        prompt.focus = prompt.options().len() - 1;

        prompt
    }

    /// Records whether the last frame showed every address and option.
    pub(crate) fn mark_shown(&self, fully_shown: bool) {
        self.fully_shown.0.store(fully_shown, Ordering::Relaxed);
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

    /// Applies one key press: a letter picks its option, `Esc` cancels, the
    /// arrows and `Tab` move the focus, and `Enter` picks the focused
    /// option. A release, a repeat of a held key, and a letter held with
    /// `Ctrl` or `Alt` do nothing, so a key held down or a shortcut meant
    /// for another mode cannot confirm an address.
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> RemoteConfirmationDecision {
        if key.kind != KeyEventKind::Press
            || key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return RemoteConfirmationDecision::Stay;
        }
        if !self.fully_shown.0.load(Ordering::Relaxed) {
            return match key.code {
                KeyCode::Esc => RemoteConfirmationDecision::Cancel,
                KeyCode::Char(character) if character.eq_ignore_ascii_case(&'n') => {
                    RemoteConfirmationDecision::Cancel
                }
                _ => RemoteConfirmationDecision::Stay,
            };
        }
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
