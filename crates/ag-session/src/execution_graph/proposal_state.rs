//! Durable proposal inspection and explicit action contracts.

use std::collections::{BTreeMap, BTreeSet};

use ag_protocol::{
    GraphProposal, GraphProposalOutcome, GraphProposalResponse, GraphProposalTargetKind,
    QuestionItem, TurnPrompt, TurnPromptAttachment,
};
use serde::{Deserialize, Serialize};

use super::{ExecutionGraph, ExecutionGraphStatus, GraphProposalLimits, GraphProposalResolution};
use crate::{
    AgentDefinition, AgentSelection, PermissionMode, SessionId, StartExecutionGraphRequest,
};

/// Idempotent generation admission; the host captures all other policy,
/// including which of the session's graphs the proposal may extend. The
/// request names no target: generation chooses a new graph or one of them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GenerateGraphProposalRequest {
    /// Caller delivery identity, reused on retries.
    pub id: String,
    /// Original user request and provenance.
    pub request: TurnPrompt,
    /// Owning prepared session.
    pub session_id: SessionId,
}

impl GenerateGraphProposalRequest {
    /// Asks for a proposal for the task `text`, without attachments, under
    /// the delivery identity `id`.
    #[must_use]
    pub fn from_text(id: String, session_id: SessionId, text: String) -> Self {
        Self {
            id,
            request: TurnPrompt::from_text(text),
            session_id,
        }
    }
}

/// Explicit mutation of an inspected proposal version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum GraphProposalAction {
    /// Regenerate using the captured catalog, model, and remaining call limit.
    Regenerate,
    /// Complete ordered answers to the exact question set.
    Answer(Vec<String>),
    /// Regenerate with free-form user feedback added to the history. Feedback
    /// on a clarification is recorded together with the open questions;
    /// feedback images are kept for every later generation and node.
    Revise(TurnPrompt),
    /// Accept the exact inspected version and its captured limits.
    Approve,
    /// Cancel generation or discard a pending proposal permanently.
    Cancel,
}

/// Original immutable host capture, independent of executable graphs.
///
/// A capture stored before candidates existed names the one graph it
/// extends as `base`; it loads as that graph's single candidate, without an
/// ordinal, so its proposal previews and approves as that expansion.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(from = "StoredGraphProposalState")]
pub struct GraphProposalState {
    /// Captured provider and model for generation and execution.
    #[serde(with = "super::selection")]
    pub agent: AgentSelection,
    /// The session's graphs the proposal may extend, in creation order, as
    /// the host showed them to generation when it admitted the request:
    /// each at its revision then, with its label and status. Empty when only
    /// a new graph can be proposed. Approval appends nodes to the chosen one
    /// only while that revision is still current.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<GraphProposalCandidate>,
    /// Captured enabled agent definitions.
    pub definitions: Vec<AgentDefinition>,
    /// Original delivery request.
    pub input: GenerateGraphProposalRequest,
    /// Captured host ceilings; no action replenishes them.
    pub limits: GraphProposalLimits,
    /// Graphs that could have been extended but were not shown, because the
    /// host shows generation a bounded number of candidates. Captures stored
    /// before the bound read as omitting none.
    #[serde(default)]
    pub omitted_candidates: usize,
    /// Captured permission ceiling.
    #[serde(with = "permission")]
    pub permission: PermissionMode,
    /// Current immutable generation version.
    pub version: GraphProposalVersion,
}

/// A [`GraphProposalState`] as stored, including the `base` graph captures
/// named before candidates existed.
#[derive(Deserialize)]
struct StoredGraphProposalState {
    #[serde(with = "super::selection")]
    agent: AgentSelection,
    #[serde(default)]
    base: Option<ExecutionGraph>,
    #[serde(default)]
    candidates: Vec<GraphProposalCandidate>,
    definitions: Vec<AgentDefinition>,
    input: GenerateGraphProposalRequest,
    limits: GraphProposalLimits,
    #[serde(default)]
    omitted_candidates: usize,
    #[serde(with = "permission")]
    permission: PermissionMode,
    version: GraphProposalVersion,
}

impl From<StoredGraphProposalState> for GraphProposalState {
    fn from(stored: StoredGraphProposalState) -> Self {
        let mut candidates = stored.candidates;
        if candidates.is_empty()
            && let Some(base) = stored.base
        {
            // The legacy capture recorded no status; generation reads it
            // only if the proposal is generated again.
            candidates.push(GraphProposalCandidate {
                graph: base,
                label: None,
                ordinal: None,
                shares_label: false,
                status: ExecutionGraphStatus::Running,
            });
        }

        Self {
            agent: stored.agent,
            candidates,
            definitions: stored.definitions,
            input: stored.input,
            limits: stored.limits,
            omitted_candidates: stored.omitted_candidates,
            permission: stored.permission,
            version: stored.version,
        }
    }
}

impl GraphProposalState {
    /// Resolves where `proposal` puts its nodes, against the graphs this
    /// capture showed generation.
    ///
    /// A target's `kind` decides which of its keys apply, and the others are
    /// ignored, so a label copied beside a `graph_id` changes nothing. A new
    /// graph keeps its label cleaned by [`ExecutionGraph::clean_label`]. An
    /// expansion must name one captured graph by the `graph_id` it was shown
    /// under and at the revision it was shown at.
    ///
    /// A proposal without a target was generated before proposals named
    /// one: it is a new unlabeled graph when no graph was shown, and an
    /// expansion of the [legacy base](GraphProposalCandidate::ordinal) when
    /// that was captured; otherwise the choice is unknown.
    ///
    /// # Errors
    /// Returns why the choice is invalid, as text a host can show; hosts ask
    /// the user instead of choosing a graph themselves.
    pub fn choice(&self, proposal: &GraphProposal) -> Result<GraphProposalChoice<'_>, String> {
        let Some(target) = &proposal.target else {
            return match self.candidates.as_slice() {
                [] => Ok(GraphProposalChoice::NewGraph { label: None }),
                [legacy] if legacy.ordinal.is_none() => Ok(GraphProposalChoice::Expansion(legacy)),
                _ => Err(
                    "The proposal did not say whether it starts a new graph or adds to one of \
                     this session's graphs"
                        .into(),
                ),
            };
        };
        if target.kind == GraphProposalTargetKind::NewGraph {
            return Ok(GraphProposalChoice::NewGraph {
                label: target
                    .label
                    .as_deref()
                    .and_then(ExecutionGraph::clean_label),
            });
        }
        let (Some(graph_id), Some(revision)) = (&target.graph_id, target.revision) else {
            return Err(
                "The proposal adds to a graph without naming its `graph_id` and `revision`".into(),
            );
        };
        let candidate = self
            .candidates
            .iter()
            .find(|candidate| candidate.handle() == *graph_id)
            .ok_or_else(|| {
                format!(
                    "The proposal adds to `{graph_id}`, which is not one of this session's graphs \
                     that can take more work"
                )
            })?;
        if candidate.graph.revision.get() != revision {
            return Err(format!(
                "The proposal adds to `{graph_id}` at revision {revision}, but that graph was \
                 shown at revision {}",
                candidate.graph.revision
            ));
        }

        Ok(GraphProposalChoice::Expansion(candidate))
    }

    /// Resolves `proposal` into the launch approving the current version
    /// starts for `choice`: a new graph with the captured execution limit as
    /// its fixed budget, or the expanded next revision of the chosen graph,
    /// whose added nodes spend from the budgets fixed when it launched.
    ///
    /// # Errors
    /// Rejects everything [`GraphProposalResolution`] rejects.
    pub fn launch(
        &self,
        choice: &GraphProposalChoice<'_>,
        proposal: &GraphProposal,
    ) -> Result<StartExecutionGraphRequest, String> {
        let graph_id = match choice {
            GraphProposalChoice::NewGraph { .. } => {
                format!("proposal:{}:{}", self.input.id, self.version.number)
            }
            GraphProposalChoice::Expansion(candidate) => candidate.graph.id.clone(),
        };
        let resolution = GraphProposalResolution {
            agent: self.agent,
            answers: &self.version.answers,
            definitions: &self.definitions,
            graph_id: &graph_id,
            limits: &self.limits,
            permission: self.permission,
            request: &self.input.request,
            revision_attachments: &self.version.attachments,
            session_id: &self.input.session_id,
        };

        Ok(match choice {
            GraphProposalChoice::NewGraph { .. } => StartExecutionGraphRequest {
                graph: resolution.resolve(proposal)?,
                provider_call_limits: BTreeMap::from([(
                    format!("{graph_id}:calls"),
                    self.limits.provider_calls,
                )]),
            },
            GraphProposalChoice::Expansion(candidate) => StartExecutionGraphRequest {
                graph: resolution.resolve_expansion(&candidate.graph, proposal)?,
                provider_call_limits: BTreeMap::new(),
            },
        })
    }

    /// The captured graph the current version's resolved proposal adds to,
    /// or `None` for a new graph and for a version without a valid proposal.
    #[must_use]
    pub fn expanded_candidate(&self) -> Option<&GraphProposalCandidate> {
        let GraphProposalVersionOutcome::Generated { response, .. } = &self.version.outcome else {
            return None;
        };
        let GraphProposalOutcome::Proposal { proposal } = &response.outcome else {
            return None;
        };

        match self.choice(proposal) {
            Ok(GraphProposalChoice::Expansion(candidate)) => Some(candidate),
            _ => None,
        }
    }

    /// The question the host asks instead of guessing when a proposal's
    /// target is invalid: start a new graph or add to one of the captured
    /// graphs, offered by label.
    #[must_use]
    pub fn target_question(&self) -> QuestionItem {
        let mut question = QuestionItem::new(
            "Should this request start a new execution graph, or add work to one of this \
             session's graphs?",
        );
        question.options = std::iter::once("Start a new graph".to_string())
            .chain(
                self.candidates
                    .iter()
                    .map(|candidate| format!("Add to {}", candidate.name())),
            )
            .collect();

        question
    }
}

/// One existing graph a proposal may extend, as captured when the host
/// admitted the request.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GraphProposalCandidate {
    /// Snapshot at the revision current at admission.
    pub graph: ExecutionGraph,
    /// Purpose label stored beside the graph, if it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The graph's ordinal, as [`ExecutionGraph::display_name`] numbers the
    /// session's proposal-launched graphs. `None` only for the graph a
    /// proposal stored before proposals named a target was captured to
    /// extend, its legacy base.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<usize>,
    /// Whether another proposal-launched graph of the session shares the
    /// label, so the name carries the ordinal too.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub shares_label: bool,
    /// Status of the graph at admission.
    pub status: ExecutionGraphStatus,
}

impl GraphProposalCandidate {
    /// The `graph_id` generation knows the candidate by: a short handle such
    /// as `graph-2` from its ordinal, never the host's graph identity, which
    /// only a legacy base, which has no ordinal, is known by.
    #[must_use]
    pub fn handle(&self) -> String {
        self.ordinal.map_or_else(
            || self.graph.id.clone(),
            |ordinal| format!("graph-{ordinal}"),
        )
    }

    /// The candidate as generation sees it: its handle, revision, label,
    /// status, and compact node list, with the `withdrawn` nodes marked as
    /// [`ExecutionGraph::proposal_input`] marks them.
    #[must_use]
    pub fn proposal_input(&self, withdrawn: &BTreeSet<String>) -> serde_json::Value {
        serde_json::json!({
            "graph_id": self.handle(),
            "label": self.label,
            "nodes": self.graph.proposal_input(withdrawn),
            "revision": self.graph.revision,
            "status": self.status,
        })
    }

    /// How the user knows the candidate, as [`ExecutionGraph::display_name`]
    /// names it; a legacy base, which has no ordinal and no label, by its
    /// graph identity.
    #[must_use]
    pub fn name(&self) -> String {
        self.ordinal.map_or_else(
            || format!("graph {}", self.graph.id),
            |ordinal| {
                ExecutionGraph::display_name(self.label.as_deref(), ordinal, self.shares_label)
            },
        )
    }
}

/// Where a proposal version's nodes go, as [`GraphProposalState::choice`]
/// resolves its target.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GraphProposalChoice<'a> {
    /// More nodes for this captured graph.
    Expansion(&'a GraphProposalCandidate),
    /// A new graph with this cleaned purpose label, if any.
    NewGraph {
        /// Label stored beside the new graph.
        label: Option<String>,
    },
}

/// A generation reservation becomes terminal once; later work gets a new
/// version.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GraphProposalVersion {
    /// Complete answer set supplied to this generation, in question order.
    pub answers: Vec<String>,
    /// Approval receipt, bound to this exact outcome and limits.
    pub approval: Option<GraphProposalApproval>,
    /// Revision feedback images, oldest first, delivered after the original
    /// request images.
    #[serde(default)]
    pub attachments: Vec<TurnPromptAttachment>,
    /// Terminal discard flag, including cancellation during generation.
    pub is_cancelled: bool,
    /// Consecutive host-assigned generation version.
    pub number: u32,
    /// Generation progress, clarification, failure, or resolved preview.
    pub outcome: GraphProposalVersionOutcome,
    /// Parent reference used to locate the exact generating worker run.
    pub parent_id: String,
    /// Worker-owned utility identity, captured on completion when available.
    pub utility_run_id: Option<String>,
}

/// Generation outcome; only a resolved preview can be approved.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum GraphProposalVersionOutcome {
    /// Reserved durably before worker submission; restart never resubmits it.
    Generating,
    /// Complete wire response and optional executable resolution.
    Generated {
        /// Resolved graph and fixed execution budgets, absent for
        /// clarification. For an expansion, the expanded next revision of
        /// the captured base, with no budgets of its own.
        launch: Option<Box<StartExecutionGraphRequest>>,
        /// Model-authored proposal or clarification.
        response: GraphProposalResponse,
    },
    /// Failed generation or rejected resolution; requires an explicit retry.
    Failed(String),
}

/// First decision recorded for a chat reply to one proposal version.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GraphProposalReplyOutcome {
    /// Approve the exact replied-to version and start execution.
    Approve,
    /// Discard the proposal permanently.
    Cancel,
    /// Regenerate with the reply as answers or feedback.
    Revise,
}

/// Receipt for one exact-version approval, separate from output acceptance.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct GraphProposalApproval {
    /// Published executable snapshot identity, or the expanded graph's.
    pub graph_id: String,
    /// Captured ceilings inspected with the approved version.
    pub limits: GraphProposalLimits,
    /// Exact inspected generation version.
    pub version: u32,
}

mod permission {
    use std::borrow::Borrow;

    use serde::{Deserialize, Deserializer, Serializer, de};

    use crate::PermissionMode;

    pub(super) fn serialize<S: Serializer>(
        value: impl Borrow<PermissionMode>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(value.borrow().label())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<PermissionMode, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(de::Error::custom)
    }
}

#[cfg(test)]
#[path = "proposal_state_test.rs"]
mod tests;
