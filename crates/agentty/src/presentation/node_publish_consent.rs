//! The prompt that asks the user to allow publishing a session's node
//! branches: what it says, which remote and address it names, and what its
//! keys do.

use std::sync::atomic::Ordering;

use ag_forge::ForgeKind;
use ag_git::RemoteAddresses;
use ag_session::{CommitIdentity, SessionNodePublish};
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

use super::remote_confirmation::SeenInFull;
use crate::domain::session::SessionId;

/// What the user decides about publishing the session's node branches.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NodePublishChoice {
    /// Allow publishing to the remote and repository the prompt named.
    Allow,
    /// Keep publishing off for the session.
    Decline,
}

/// What a key did in the prompt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NodePublishConsentDecision {
    /// The user closed the prompt without deciding.
    Later,
    /// The user decided.
    Choose(NodePublishChoice),
    /// The prompt stays open.
    Stay,
}

/// What the host asks before it pushes a session's node branches: the
/// remote, the repository it resolves to, and the identity the commits are
/// published under. The answer is recorded for exactly what is shown here.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodePublishConsentPrompt {
    /// The forge the repository is on.
    pub(crate) forge: ForgeKind,
    /// The identity node commits are published under.
    pub(crate) identity: CommitIdentity,
    /// The remote the branches are pushed to.
    pub(crate) remote_name: String,
    /// The web address of the repository the remote resolves to.
    pub(crate) repository_url: String,
    /// The session whose node branches are published.
    pub(crate) session_id: SessionId,
    /// Whether the focus is on allowing; the prompt starts on declining.
    focus_allow: bool,
    /// Whether the last frame showed every line and both options. Only
    /// closing the prompt works until one did, so nothing is allowed unseen,
    /// and a key typed ahead of the first frame decides nothing.
    fully_shown: SeenInFull,
}

impl NodePublishConsentPrompt {
    /// Builds the prompt for `session_id`, focused on declining.
    pub(crate) fn new(
        session_id: SessionId,
        forge: ForgeKind,
        (remote_name, repository_url): (&str, &str),
        identity: CommitIdentity,
    ) -> Self {
        Self {
            forge,
            identity,
            remote_name: remote_name.to_string(),
            repository_url: repository_url.to_string(),
            session_id,
            focus_allow: false,
            fully_shown: SeenInFull::default(),
        }
    }

    /// The title of the prompt.
    pub(crate) fn title(&self) -> String {
        format!("Publish node branches to {}?", self.forge.display_name())
    }

    /// The paragraphs of the prompt, each as one string: the question, what
    /// happens when the user allows it, and what keeps it safe. The remote,
    /// its address, and the identity are written out whole, with control and
    /// invisible characters shown as `\u{..}`.
    pub(crate) fn paragraphs(&self) -> Vec<String> {
        let remote = RemoteAddresses::display_text(&self.remote_name);
        let address = RemoteAddresses::display_address(&self.repository_url);
        let identity = self.identity_text();
        let noun = self.forge.review_request_name();

        vec![
            format!("Publish this session's node branches to `{remote}` at {address}?"),
            format!(
                "Agentty will push each finished node's branch there, as commits by {identity}, \
                 and open a draft {noun} for it with `{}`.",
                self.forge.cli_name()
            ),
            "Nothing is pushed until you answer yes. Agents can change `origin`; allow only a \
             repository you recognize."
                .to_string(),
        ]
    }

    /// Records whether the last frame showed everything.
    pub(crate) fn mark_shown(&self, fully_shown: bool) {
        self.fully_shown.0.store(fully_shown, Ordering::Relaxed);
    }

    /// Whether the focus is on allowing.
    pub(crate) fn focus_allow(&self) -> bool {
        self.focus_allow
    }

    /// The decision to store for `choice`, as of `decided_at` in Unix
    /// seconds, covering exactly the remote, repository, and identity the
    /// prompt showed.
    pub(crate) fn decision(
        &self,
        choice: NodePublishChoice,
        decided_at: i64,
    ) -> SessionNodePublish {
        SessionNodePublish {
            session_id: self.session_id.clone(),
            remote_name: self.remote_name.clone(),
            repository_url: self.repository_url.clone(),
            is_enabled: choice == NodePublishChoice::Allow,
            identity: Some(self.identity.clone()),
            decided_at,
        }
    }

    /// What the chat says after the user allowed publishing.
    pub(crate) fn allowed_notice(&self) -> String {
        format!(
            "Publishing node branches to `{}` at {} is on, under {}.",
            RemoteAddresses::display_text(&self.remote_name),
            RemoteAddresses::display_address(&self.repository_url),
            self.identity_text()
        )
    }

    /// What the chat says after the user declined.
    pub(crate) fn declined_notice() -> String {
        "Publishing is off for this session's node branches. Press P in the graph view to turn it \
         on."
        .to_string()
    }

    /// The identity as the prompt shows it.
    fn identity_text(&self) -> String {
        format!(
            "{} <{}>",
            RemoteAddresses::display_text(&self.identity.name),
            RemoteAddresses::display_text(&self.identity.email)
        )
    }

    /// Applies one key press: `y` allows, `n` declines, `Esc` closes the
    /// prompt without deciding, the arrows and `Tab` move the focus, and
    /// `Enter` picks the focused option. A release, a repeat of a held key,
    /// and a letter held with `Ctrl` or `Alt` do nothing, so a key held down
    /// or a shortcut meant for another mode cannot allow publishing.
    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> NodePublishConsentDecision {
        if key.kind != KeyEventKind::Press
            || key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return NodePublishConsentDecision::Stay;
        }
        if !self.fully_shown.0.load(Ordering::Relaxed) {
            return match key.code {
                KeyCode::Esc => NodePublishConsentDecision::Later,
                _ => NodePublishConsentDecision::Stay,
            };
        }
        match key.code {
            KeyCode::Esc => NodePublishConsentDecision::Later,
            KeyCode::Enter if self.focus_allow => {
                NodePublishConsentDecision::Choose(NodePublishChoice::Allow)
            }
            KeyCode::Enter => NodePublishConsentDecision::Choose(NodePublishChoice::Decline),
            KeyCode::Char(character) if character.eq_ignore_ascii_case(&'y') => {
                NodePublishConsentDecision::Choose(NodePublishChoice::Allow)
            }
            KeyCode::Char(character) if character.eq_ignore_ascii_case(&'n') => {
                NodePublishConsentDecision::Choose(NodePublishChoice::Decline)
            }
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => {
                self.focus_allow = !self.focus_allow;

                NodePublishConsentDecision::Stay
            }
            _ => NodePublishConsentDecision::Stay,
        }
    }
}

#[cfg(test)]
#[path = "node_publish_consent_test.rs"]
mod tests;
