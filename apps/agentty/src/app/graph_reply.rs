//! Routes one chat message to the graph work that waits for it.
//!
//! Several items can wait for a chat reply at once: the session's pending
//! proposal, node questions, and outputs awaiting acceptance, across all of
//! its graphs. They are answered one at a time in the order they arose: the
//! composer names the item the next reply answers, and the session view's
//! `n` key moves to another one. A reply is bound to exactly one item and is
//! never applied to an item the user was not shown: when the item the
//! composer named no longer waits, or an item arose that the composer did
//! not name yet, the reply is rejected and its draft kept.
//!
//! Terminal composer messages and session API messages share this routing. A
//! session API message never follows the terminal's `n` choice. It answers
//! only the pending proposal, a node question, or an output of the graph the
//! latest proposal launched, in that order; when only outputs of other
//! graphs wait, it is rejected with the first one's name. A message that no
//! graph work waits for continues through ordinary message admission.

use std::cmp::Reverse;

use ag_protocol::{OrchestratorBriefWaitingItem, OrchestratorBriefWaitingKind};
use ag_session::{GraphProposalState, SessionError};

use crate::app::graph_node_reply::AwaitingNode;
use crate::app::graph_output_reply::AwaitingOutput;
use crate::app::graph_snapshot::SessionGraphSnapshot;
use crate::app::orchestrator_brief::{BriefWaiting, WaitTarget};
use crate::app::{App, AppServices};
use crate::domain::session::SessionId;
use crate::domain::transcript_notice::TranscriptNotice;
use crate::domain::turn_prompt::TurnPrompt;
use crate::presentation::graph_chat::{
    GraphReplyBinding, GraphReplyItem, GraphReplyTarget, PROPOSAL_REPLY_TITLE, code_span,
};

/// Caller-neutral result of a chat message routed to waiting graph work.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum GraphReplyOutcome {
    /// The reply was recorded or admitted; its decision or continuation runs
    /// in the background.
    Accepted,
    /// The reply was not recorded. Any notice is already in the session
    /// transcript, so callers only report the error.
    Rejected(SessionError),
}

impl GraphReplyOutcome {
    /// Converts the outcome into an admission acknowledgement.
    ///
    /// # Errors
    /// Returns the rejection error when the reply was not recorded.
    pub(crate) fn into_result(self) -> Result<(), SessionError> {
        match self {
            Self::Accepted => Ok(()),
            Self::Rejected(error) => Err(error),
        }
    }
}

/// One item waiting for a chat reply, with what routing needs to act on it.
pub(crate) struct PendingGraphReply {
    /// What the reply acts on.
    pub(crate) kind: PendingGraphReplyKind,
    /// How the composer names the item.
    pub(crate) title: String,
    /// When the item began waiting, in Unix seconds; unknown times sort
    /// first.
    arose_at: i64,
    /// Tie-breakers for items that arose in the same second: the position of
    /// the item's graph in creation order, then of its node in declaration
    /// order. A proposal sorts after every graph.
    order: (usize, usize),
}

impl PendingGraphReply {
    /// The stable identity of the item while it waits.
    pub(crate) fn target(&self) -> GraphReplyTarget {
        match &self.kind {
            PendingGraphReplyKind::Output(output) => GraphReplyTarget::Output {
                result_id: output.reference.id.clone(),
            },
            PendingGraphReplyKind::Proposal(state) => GraphReplyTarget::Proposal {
                proposal_id: state.input.id.clone(),
            },
            PendingGraphReplyKind::Question(node) => GraphReplyTarget::Question {
                execution: node.execution.clone(),
            },
        }
    }

    /// The item as the composer and the sidebar name it.
    pub(crate) fn item(&self) -> GraphReplyItem {
        GraphReplyItem {
            target: self.target(),
            title: self.title.clone(),
        }
    }

    /// The item as an orchestrator brief shows it, with the identity of its
    /// graph for the brief to name by handle; the item's own `graph` is
    /// left for the brief to fill. A question shows its text, while an
    /// output shows only its name, since its body is long and the
    /// inspector shows it.
    pub(crate) fn brief_item(&self) -> BriefWaiting {
        match &self.kind {
            PendingGraphReplyKind::Output(output) => BriefWaiting {
                graph_id: Some(output.reference.graph_id.clone()),
                item: OrchestratorBriefWaitingItem {
                    graph: None,
                    kind: OrchestratorBriefWaitingKind::Output,
                    node: Some(output.node.id.clone()),
                    text: format!(
                        "Output `{}` waits for acceptance.",
                        output.reference.output_name
                    ),
                },
                target: Some(WaitTarget::Output(Box::new(output.reference.clone()))),
            },
            PendingGraphReplyKind::Proposal(state) => BriefWaiting {
                graph_id: None,
                item: OrchestratorBriefWaitingItem {
                    graph: None,
                    kind: OrchestratorBriefWaitingKind::Proposal,
                    node: None,
                    text: format!(
                        "Graph proposal v{} waits for the user's approval.",
                        state.version.number
                    ),
                },
                target: None,
            },
            PendingGraphReplyKind::Question(node) => BriefWaiting {
                graph_id: Some(node.graph.id.clone()),
                item: OrchestratorBriefWaitingItem {
                    graph: None,
                    kind: OrchestratorBriefWaitingKind::Question,
                    node: Some(node.node_id.clone()),
                    text: node
                        .questions
                        .iter()
                        .map(|question| question.text.as_str())
                        .collect::<Vec<_>>()
                        .join("\n"),
                },
                target: Some(WaitTarget::Question(node.execution.clone())),
            },
        }
    }
}

/// What a waiting item a chat reply acts on is.
pub(crate) enum PendingGraphReplyKind {
    /// An output version a pending node waits to see accepted.
    Output(Box<AwaitingOutput>),
    /// The session's pending graph proposal.
    Proposal(Box<GraphProposalState>),
    /// A node execution waiting for answers to its questions.
    Question(Box<AwaitingNode>),
}

impl App {
    /// Routes one chat message to the waiting item `binding` allows.
    ///
    /// Returns `None` when no graph work waits, so the caller continues
    /// ordinary routing. A message bound to an item that no longer waits,
    /// or sent while an item waits that the composer did not name, is
    /// rejected with a notice and leaves the draft for the user to send
    /// again.
    ///
    /// In an orchestrated session a terminal message the composer did not
    /// move to an item reaches the session's orchestrator instead, through
    /// ordinary routing; the session API keeps answering items first.
    pub(crate) async fn submit_graph_reply(
        &mut self,
        session_id: &SessionId,
        prompt: &TurnPrompt,
        binding: GraphReplyBinding,
    ) -> Option<GraphReplyOutcome> {
        if matches!(
            binding,
            GraphReplyBinding::Next | GraphReplyBinding::Shown(None)
        ) && self.routes_to_orchestrator(session_id).await
        {
            return None;
        }
        let mut replies = match self.services.pending_graph_replies(session_id).await {
            Ok(replies) => replies,
            Err(error) => {
                return Some(
                    self.reject_graph_reply(session_id, &format!("Graph reply: {error}"))
                        .await,
                );
            }
        };
        let position = match binding {
            GraphReplyBinding::Api => {
                let title = replies.first()?.title.clone();
                let output_graph = match self.api_output_graph_id(session_id).await {
                    Ok(output_graph) => output_graph,
                    Err(error) => {
                        let message = format!("Graph reply: {error}");

                        return Some(self.reject_graph_reply(session_id, &message).await);
                    }
                };
                let Some(position) = api_reply_position(&replies, output_graph.as_deref()) else {
                    let message = format!(
                        "{} waits for a reply that this view does not show. Reply to it in the \
                         terminal, or accept its output from the graph view.",
                        code_span(&title)
                    );

                    return Some(self.reject_graph_reply(session_id, &message).await);
                };

                position
            }
            GraphReplyBinding::Next => {
                if replies.is_empty() {
                    return None;
                }

                self.chosen_reply(session_id, &replies)
            }
            GraphReplyBinding::Shown(None) => {
                let first = replies.first()?;
                let message = format!(
                    "{} now waits for a reply. Check the composer title and send again.",
                    code_span(&first.title)
                );

                return Some(self.reject_graph_reply(session_id, &message).await);
            }
            GraphReplyBinding::Shown(Some(shown)) => {
                let Some(position) = replies.iter().position(|reply| reply.target() == shown)
                else {
                    return Some(self.reject_graph_reply(session_id, REPLY_TARGET_GONE).await);
                };

                position
            }
        };
        // A reply starts agent work, which a waiting restart holds; the
        // composer keeps the reply to send once the hold ends.
        if self.services.work_hold().is_held() {
            return Some(
                self.reject_graph_reply(session_id, crate::app::restart::NEW_WORK_HELD_MESSAGE)
                    .await,
            );
        }
        let reply = replies.swap_remove(position);
        let outcome = match reply.kind {
            PendingGraphReplyKind::Output(output) => {
                self.reply_to_graph_output(session_id, *output, prompt)
                    .await
            }
            PendingGraphReplyKind::Proposal(state) => {
                self.reply_to_graph_proposal(session_id, &state, prompt)
                    .await
            }
            PendingGraphReplyKind::Question(node) => {
                self.reply_to_graph_node(session_id, *node, prompt).await
            }
        };
        self.graph_chat.invalidate();

        Some(outcome)
    }
}

impl App {
    /// Whether `session_id`'s chat orchestrates its graphs, so a terminal
    /// message reaches its orchestrator by default; a failed read keeps the
    /// message on its graph reply.
    async fn routes_to_orchestrator(&self, session_id: &SessionId) -> bool {
        self.services
            .db()
            .session_orchestration()
            .load_session_orchestration(session_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|orchestration| orchestration.is_enabled)
    }
}

impl AppServices {
    /// Lists what waits for a chat reply in `session_id`, in the order the
    /// items arose: its latest proposal while it is pending, node questions
    /// of every graph that is not canceled, and the outputs awaiting
    /// acceptance [`AppServices::awaiting_outputs_in`] lists. An item whose
    /// earlier reply is still being decided stays listed, and a new reply to
    /// it is rejected until the decision ends. The session's orchestrator
    /// brief shows the same items.
    ///
    /// # Errors
    /// Returns a displayable error when a proposal or graph lookup fails.
    pub(crate) async fn pending_graph_replies(
        &self,
        session_id: &SessionId,
    ) -> Result<Vec<PendingGraphReply>, String> {
        let proposal = self.pending_graph_proposal(session_id).await?;
        let snapshot = self
            .session_graph_snapshot(session_id)
            .await
            .map_err(|error| error.to_string())?;

        self.graph_replies_of(session_id, proposal, &snapshot).await
    }

    /// Lists what waits for a chat reply in `session_id`, as
    /// [`Self::pending_graph_replies`] does, from `snapshot`.
    ///
    /// # Errors
    /// Returns a displayable error when a proposal or graph lookup fails.
    pub(crate) async fn pending_graph_replies_in(
        &self,
        session_id: &SessionId,
        snapshot: &SessionGraphSnapshot,
    ) -> Result<Vec<PendingGraphReply>, String> {
        let proposal = self.pending_graph_proposal(session_id).await?;

        self.graph_replies_of(session_id, proposal, snapshot).await
    }

    /// Orders the pending `proposal` and what waits in `snapshot`.
    ///
    /// # Errors
    /// Returns a displayable error when a graph lookup fails.
    pub(crate) async fn graph_replies_of(
        &self,
        session_id: &SessionId,
        proposal: Option<GraphProposalState>,
        snapshot: &SessionGraphSnapshot,
    ) -> Result<Vec<PendingGraphReply>, String> {
        let repository = self.db().graphs();
        let graphs = snapshot.definitions();
        let names = self.graph_names(session_id, &graphs).await?;
        let mut replies = Vec::new();
        if let Some(state) = proposal {
            let arose_at = self
                .db()
                .graph_proposals()
                .created_at(&state.input.id)
                .await
                .map_err(|error| error.to_string())?
                .unwrap_or_default();
            replies.push(PendingGraphReply {
                arose_at,
                kind: PendingGraphReplyKind::Proposal(Box::new(state)),
                order: (graphs.len(), 0),
                title: PROPOSAL_REPLY_TITLE.to_string(),
            });
        }
        for node in self.awaiting_nodes_in(snapshot) {
            let arose_at = repository
                .task_question_message(&node.execution)
                .await
                .map_err(|error| error.to_string())?
                .map_or_default(|message| message.created_at);
            replies.push(PendingGraphReply {
                arose_at,
                order: names.order(&node.graph.id, &node.node_id),
                title: names.title(&node.graph.id, &node.node_id),
                kind: PendingGraphReplyKind::Question(Box::new(node)),
            });
        }
        for (output, arose_at) in self.awaiting_outputs_in(snapshot).await? {
            let graph_id = output.reference.graph_id.clone();
            replies.push(PendingGraphReply {
                arose_at,
                order: names.order(&graph_id, &output.node.id),
                title: names.title(&graph_id, &output.node.id),
                kind: PendingGraphReplyKind::Output(Box::new(output)),
            });
        }
        replies.sort_by_key(|reply| (reply.arose_at, reply.order));

        Ok(replies)
    }
}

impl App {
    /// Returns the item the next chat reply in `session_id` answers: the one
    /// the user moved to with `n` while it still waits, or else the one that
    /// arose first.
    ///
    /// # Errors
    /// Returns a displayable error when a proposal or graph lookup fails.
    pub(crate) async fn next_graph_reply(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<PendingGraphReply>, String> {
        let mut replies = self.services.pending_graph_replies(session_id).await?;
        if replies.is_empty() {
            return Ok(None);
        }
        let position = self.chosen_reply(session_id, &replies);

        Ok(Some(replies.swap_remove(position)))
    }

    /// Returns the item a session API message in `session_id` answers, as
    /// [`api_reply_position`] chooses it, or `None` when no item it may
    /// answer waits.
    ///
    /// # Errors
    /// Returns a displayable error when a proposal or graph lookup fails.
    pub(crate) async fn api_graph_reply(
        &self,
        session_id: &SessionId,
    ) -> Result<Option<PendingGraphReply>, String> {
        let mut replies = self.services.pending_graph_replies(session_id).await?;
        if replies.is_empty() {
            return Ok(None);
        }
        let output_graph = self.api_output_graph_id(session_id).await?;

        Ok(api_reply_position(&replies, output_graph.as_deref())
            .map(|position| replies.swap_remove(position)))
    }

    /// The graph whose outputs a session API message may answer: the one the
    /// latest proposal launched or extended, once it is approved. A canceled
    /// latest proposal never hides the graph that still waits: the newest
    /// approved proposal then names it.
    ///
    /// # Errors
    /// Returns a displayable error when a proposal read fails.
    async fn api_output_graph_id(&self, session_id: &SessionId) -> Result<Option<String>, String> {
        let proposals = self.services.db().graph_proposals();
        let latest = proposals
            .latest(session_id)
            .await
            .map_err(|error| error.to_string())?;
        let Some(latest) = latest else {
            return Ok(None);
        };
        let approval = if latest.version.is_cancelled && latest.version.approval.is_none() {
            proposals
                .list(session_id)
                .await
                .map_err(|error| error.to_string())?
                .into_iter()
                .rev()
                .find_map(|state| state.version.approval)
        } else {
            latest.version.approval
        };

        Ok(approval.map(|approval| approval.graph_id))
    }

    /// Where the item the next reply in `session_id` answers sits in
    /// `replies`: the one the user moved to with `n` while it still waits,
    /// or else the first.
    fn chosen_reply(&self, session_id: &SessionId, replies: &[PendingGraphReply]) -> usize {
        self.graph_chat
            .choice(session_id)
            .and_then(|choice| replies.iter().position(|reply| reply.target() == *choice))
            .unwrap_or_default()
    }

    /// Reports a rejected reply in the session transcript and returns it.
    async fn reject_graph_reply(&self, session_id: &SessionId, message: &str) -> GraphReplyOutcome {
        self.append_prompt_status_line(session_id, TranscriptNotice::ReplyError, message)
            .await;

        GraphReplyOutcome::Rejected(SessionError::Operation(message.to_string()))
    }
}

/// Where the item a session API message answers sits in `replies`: the
/// pending proposal first, then the node question asked last, whose
/// questions the session snapshot reports, then the first output awaiting
/// acceptance in `output_graph`. `None` when none of them waits.
fn api_reply_position(replies: &[PendingGraphReply], output_graph: Option<&str>) -> Option<usize> {
    replies
        .iter()
        .enumerate()
        .filter_map(|(index, reply)| {
            let rank = match &reply.kind {
                PendingGraphReplyKind::Proposal(_) => (2, 0),
                PendingGraphReplyKind::Question(_) => (1, reply.arose_at),
                PendingGraphReplyKind::Output(output)
                    if Some(output.reference.graph_id.as_str()) == output_graph =>
                {
                    (0, -reply.arose_at)
                }
                PendingGraphReplyKind::Output(_) => return None,
            };

            Some((rank, Reverse(index)))
        })
        .max()
        .map(|(_, Reverse(index))| index)
}

/// Rejection of a reply whose item stopped waiting before it was sent.
const REPLY_TARGET_GONE: &str = "The graph item the composer named no longer waits for a reply. \
                                 Check the composer title and send again.";

#[cfg(test)]
#[path = "graph_reply_test.rs"]
mod tests;
