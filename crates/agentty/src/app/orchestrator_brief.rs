//! The status brief that a user chat turn of an orchestrated session reads,
//! and the scope of targets that turn's graph directives may name.
//!
//! A session orchestrates its graphs once the approval of its first graph
//! proposal switched orchestration on. Each user chat turn of such a
//! session then carries a brief, built at turn start from this session's
//! own graphs only: the graphs a new graph request may extend, with their
//! nodes as the inspector projects them, what waits for a reply, the
//! session document's newest entries, the agent catalog, and the shared
//! limits. Every string from a node, a note, a question, an error, or a
//! repository agent is untrusted; the adapter that renders the brief
//! strips hidden characters and escapes it. The scope keeps exactly the
//! handles and identifiers the bounded brief lists, so a directive can name
//! nothing the turn was not shown.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use ag_protocol::{
    GraphDirective, GraphDirectiveItem, GraphDirectiveKind, OrchestratorBrief,
    OrchestratorBriefAgent, OrchestratorBriefCount, OrchestratorBriefGraph,
    OrchestratorBriefLimits, OrchestratorBriefNode, OrchestratorBriefNote,
    OrchestratorBriefWaitingItem,
};
use ag_session::{
    AgentDefinitionSummary, EnvId, ExecutionGraphProgress, ExecutionGraphStatus,
    GraphBlockedReason, GraphNodeProgress, GraphNodeStatus, GraphProposalCandidate,
    SessionDocumentAuthor, SessionDocumentEntry, SessionError, TASK_WORKTREE_LIMIT,
};
use ag_worker::GraphWriterUse;
use async_trait::async_trait;

use crate::app::AppServices;
use crate::app::graph_reply::PendingGraphReply;
use crate::domain::session::SessionId;
use crate::infra::db::{DbError, SessionOrchestration};
use crate::presentation::execution_graph::blocked_reason_labels;

/// Directive kinds the host applies. None yet: an orchestrator turn only
/// describes the graphs, and the host refuses every directive it sends.
pub(crate) const APPLIED_DIRECTIVE_KINDS: &[GraphDirectiveKind] = &[];

/// Builds the brief of a user chat turn, for the session worker.
#[async_trait]
pub(crate) trait OrchestratorBriefSource: Send + Sync {
    /// Returns the brief and its scope for a user chat turn of
    /// `session_id` whose agents resolve in `folder`, or `None` when the
    /// session does not orchestrate its graphs or its status cannot be
    /// read, so the turn runs as a plain chat turn.
    async fn orchestrator_turn(
        &self,
        session_id: &SessionId,
        folder: &Path,
    ) -> Option<OrchestratorTurn>;
}

/// A brief and the scope of the turn that reads it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct OrchestratorTurn {
    /// The report the turn reads.
    pub(crate) brief: OrchestratorBrief,
    /// What the turn's directives may name.
    pub(crate) scope: OrchestratorScope,
}

/// The targets one orchestrator turn's directives may name: exactly the
/// graph handles, node identifiers, and agent identifiers its brief lists,
/// and the directive kinds the host applies on it.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct OrchestratorScope {
    agent_ids: BTreeSet<String>,
    graphs: BTreeMap<String, ScopedGraph>,
    kinds: Vec<GraphDirectiveKind>,
}

/// One graph a brief listed, under its handle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ScopedGraph {
    /// The host's identity of the graph.
    pub(crate) graph_id: String,
    /// Nodes the brief listed.
    pub(crate) node_ids: BTreeSet<String>,
    /// Revision the brief showed.
    pub(crate) revision: u64,
}

/// Why a directive names something its turn may not act on.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum DirectiveRefusal {
    /// The host does not apply the directive's kind yet.
    KindUnavailable,
    /// A node names an agent the brief did not list.
    UnknownAgent,
    /// The directive names a graph the brief did not list, or none.
    UnknownGraph,
    /// The directive names a node its graph did not list, or none.
    UnknownNode,
    /// A `start_graph` directive names an existing graph.
    UnexpectedGraph,
}

impl DirectiveRefusal {
    /// How the transcript explains the refusal.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            Self::KindUnavailable => "graph directives are not available yet",
            Self::UnknownAgent => "it names an agent the status did not list",
            Self::UnknownGraph => "it names a graph the status did not list",
            Self::UnknownNode => "it names a node the status did not list",
            Self::UnexpectedGraph => "a new graph names no existing graph",
        }
    }
}

/// The directives of a turn's response the host reads: at most
/// [`GraphDirective::MAX_PER_RESPONSE`], in order, with how many past that
/// bound it counts without reading.
pub(crate) fn turn_directives(items: &[GraphDirectiveItem]) -> (&[GraphDirectiveItem], usize) {
    let read = items.len().min(GraphDirective::MAX_PER_RESPONSE);

    (&items[..read], items.len() - read)
}

/// The notice telling the user why the host applied none of a turn's
/// directive `items`: one line per kind and reason with its count, and one
/// for the entries past the per-response bound, so its length is bounded
/// however many the model sent. Nothing the model wrote inside an entry is
/// quoted.
pub(crate) fn refusal_notice(scope: &OrchestratorScope, items: &[GraphDirectiveItem]) -> String {
    let (read, past_bound) = turn_directives(items);
    let mut reasons = Vec::<(String, usize)>::new();
    for item in read {
        let reason = match item {
            GraphDirectiveItem::Directive(directive) => format!(
                "`{}`: {}",
                directive.kind.as_str(),
                scope
                    .check(directive)
                    .err()
                    .map_or("it was not applied", DirectiveRefusal::reason)
            ),
            GraphDirectiveItem::Invalid(_) => "a malformed directive".to_string(),
        };
        match reasons.iter_mut().find(|(known, _)| *known == reason) {
            Some((_, count)) => *count += 1,
            None => reasons.push((reason, 1)),
        }
    }
    let mut lines = vec![format!(
        "The host applied none of this turn's {} graph directive(s):",
        items.len()
    )];
    lines.extend(
        reasons
            .into_iter()
            .map(|(reason, count)| format!("- {count} × {reason}")),
    );
    if past_bound > 0 {
        lines.push(format!(
            "- {past_bound} more past the limit of {} per response",
            GraphDirective::MAX_PER_RESPONSE
        ));
    }

    lines.join("\n")
}

impl OrchestratorScope {
    /// Returns the graph a directive's handle names, as the brief showed it.
    pub(crate) fn graph(&self, handle: &str) -> Option<&ScopedGraph> {
        self.graphs.get(handle)
    }

    /// Checks that `directive` uses a kind the turn may use and names only
    /// targets its brief listed. Whether the targets still accept the
    /// action is for the host to check when it applies the directive.
    ///
    /// # Errors
    /// Returns the first reason the directive is refused.
    pub(crate) fn check(&self, directive: &GraphDirective) -> Result<(), DirectiveRefusal> {
        if !self.kinds.contains(&directive.kind) {
            return Err(DirectiveRefusal::KindUnavailable);
        }
        if directive.kind == GraphDirectiveKind::StartGraph {
            if directive.graph.is_some() {
                return Err(DirectiveRefusal::UnexpectedGraph);
            }
        } else {
            let graph = directive
                .graph
                .as_deref()
                .and_then(|handle| self.graph(handle))
                .ok_or(DirectiveRefusal::UnknownGraph)?;
            let names_node = matches!(
                directive.kind,
                GraphDirectiveKind::WithdrawNode
                    | GraphDirectiveKind::CancelNode
                    | GraphDirectiveKind::AnswerNode
                    | GraphDirectiveKind::AcceptOutput
            );
            if names_node
                && !directive
                    .node
                    .as_ref()
                    .is_some_and(|node| graph.node_ids.contains(node))
            {
                return Err(DirectiveRefusal::UnknownNode);
            }
        }
        if directive
            .nodes
            .iter()
            .any(|node| !self.agent_ids.contains(&node.agent_id))
        {
            return Err(DirectiveRefusal::UnknownAgent);
        }

        Ok(())
    }

    /// Keeps exactly what `brief` lists, after its bounds, with each
    /// listed graph's identity from `graph_ids` by handle.
    fn of(brief: &OrchestratorBrief, graph_ids: &BTreeMap<String, (String, u64)>) -> Self {
        let graphs = brief
            .graphs
            .iter()
            .filter_map(|graph| {
                let (graph_id, revision) = graph_ids.get(&graph.handle)?.clone();

                Some((
                    graph.handle.clone(),
                    ScopedGraph {
                        graph_id,
                        node_ids: graph.nodes.iter().map(|node| node.id.clone()).collect(),
                        revision,
                    },
                ))
            })
            .collect();

        Self {
            agent_ids: brief.agents.iter().map(|agent| agent.id.clone()).collect(),
            graphs,
            kinds: brief.directive_kinds.clone(),
        }
    }
}

/// What the host read for one brief.
pub(crate) struct BriefSources {
    /// Agents of the session's catalog.
    pub(crate) agents: Vec<AgentDefinitionSummary>,
    /// Newest entries of the session document, oldest first.
    pub(crate) entries: Vec<SessionDocumentEntry>,
    /// The graphs a new graph request may extend, in creation order.
    pub(crate) graphs: Vec<BriefGraph>,
    /// Whether a graph changed while the host read it.
    pub(crate) is_partial: bool,
    /// Graphs the candidate selection left out.
    pub(crate) omitted_graphs: usize,
    /// The session's pool and turns.
    pub(crate) orchestration: SessionOrchestration,
    /// What waits for a reply, in the order it arose, each with the
    /// identity of its graph, if it has one.
    pub(crate) waiting: Vec<(Option<String>, OrchestratorBriefWaitingItem)>,
    /// Task worktrees the session keeps.
    pub(crate) worktrees: usize,
    /// The shared writer pool's use.
    pub(crate) writers: GraphWriterUse,
}

/// One candidate graph with its live projection.
pub(crate) struct BriefGraph {
    /// Provider calls its budgets have left.
    pub(crate) calls_left: u64,
    /// The candidate, with its ordinal, label, and snapshot.
    pub(crate) candidate: GraphProposalCandidate,
    /// Its nodes as the inspector projects them.
    pub(crate) progress: ExecutionGraphProgress,
}

impl BriefSources {
    /// Builds the bounded brief and the scope of what it lists.
    pub(crate) fn into_turn(self) -> OrchestratorTurn {
        let handles = self
            .graphs
            .iter()
            .map(|graph| (graph.candidate.graph.id.clone(), graph.candidate.handle()))
            .collect::<BTreeMap<_, _>>();
        let graph_ids = self
            .graphs
            .iter()
            .map(|graph| {
                (
                    graph.candidate.handle(),
                    (
                        graph.candidate.graph.id.clone(),
                        graph.progress.revision.get(),
                    ),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let writers_waiting = self
            .graphs
            .iter()
            .flat_map(|graph| &graph.progress.nodes)
            .filter(|node| {
                node.blocked
                    .iter()
                    .any(|reason| matches!(reason, GraphBlockedReason::WriterCapacity { .. }))
            })
            .count();
        let brief = OrchestratorBrief {
            agents: self
                .agents
                .into_iter()
                .map(|agent| OrchestratorBriefAgent {
                    description: agent.description,
                    id: agent.id,
                })
                .collect(),
            directive_kinds: APPLIED_DIRECTIVE_KINDS.to_vec(),
            graphs: self.graphs.into_iter().map(brief_graph).collect(),
            is_partial: self.is_partial,
            limits: OrchestratorBriefLimits {
                calls_allotted_by_chat: OrchestratorBriefCount {
                    limit: self.orchestration.provider_call_pool_limit,
                    used: self.orchestration.provider_call_allotted_count,
                },
                worktrees: OrchestratorBriefCount {
                    limit: as_count(TASK_WORKTREE_LIMIT),
                    used: as_count(self.worktrees),
                },
                writers: OrchestratorBriefCount {
                    limit: as_count(self.writers.limit),
                    used: as_count(self.writers.running),
                },
                writers_waiting: u32::try_from(writers_waiting).unwrap_or(u32::MAX),
            },
            notes: self
                .entries
                .into_iter()
                .filter(|entry| !entry.text.is_empty())
                .map(|entry| OrchestratorBriefNote {
                    author: note_author(&entry.author, &handles),
                    text: entry.text,
                })
                .collect(),
            omitted_graphs: u32::try_from(self.omitted_graphs).unwrap_or(u32::MAX),
            waiting: self
                .waiting
                .into_iter()
                .map(|(graph_id, item)| OrchestratorBriefWaitingItem {
                    graph: graph_id.and_then(|graph_id| handles.get(&graph_id).cloned()),
                    ..item
                })
                .collect(),
            ..OrchestratorBrief::default()
        }
        .bounded();
        let scope = OrchestratorScope::of(&brief, &graph_ids);

        OrchestratorTurn { brief, scope }
    }
}

#[async_trait]
impl OrchestratorBriefSource for AppServices {
    async fn orchestrator_turn(
        &self,
        session_id: &SessionId,
        folder: &Path,
    ) -> Option<OrchestratorTurn> {
        // Whether the session orchestrates comes from its row alone, never
        // from a brief having been built: when the read-only orchestrator
        // turn arrives, a failed read here must not turn an orchestrated
        // session's turn back into a writing one.
        let orchestration = match self
            .db()
            .session_orchestration()
            .load_session_orchestration(session_id)
            .await
        {
            Ok(orchestration) => orchestration.filter(|orchestration| orchestration.is_enabled)?,
            Err(error) => {
                tracing::warn!(%error, "orchestration state could not be read");

                return None;
            }
        };
        match self.brief_sources(session_id, folder, orchestration).await {
            Ok(sources) => Some(sources.into_turn()),
            Err(error) => {
                tracing::warn!(%error, "orchestrator status could not be read");

                None
            }
        }
    }
}

impl AppServices {
    /// Reads everything one brief of `session_id` shows.
    ///
    /// # Errors
    /// Returns a displayable error when a graph, reply, document, or
    /// worktree read fails.
    async fn brief_sources(
        &self,
        session_id: &SessionId,
        folder: &Path,
        orchestration: SessionOrchestration,
    ) -> Result<BriefSources, String> {
        // One projection of every graph serves the candidates and the
        // waiting items, so the two cannot disagree.
        let (snapshot, (candidates, omitted_graphs)) = async {
            let snapshot = self.session_graph_snapshot(session_id).await?;
            let candidates = self.proposal_candidates_in(session_id, &snapshot).await?;

            Ok::<_, SessionError>((snapshot, candidates))
        }
        .await
        .map_err(|error| error.to_string())?;
        let waiting = self
            .pending_graph_replies_in(session_id, &snapshot)
            .await?
            .iter()
            .map(PendingGraphReply::brief_item)
            .collect();
        // One conversion for every store read, which fail alike.
        let (graphs, entries, worktrees) = async {
            let mut graphs = Vec::new();
            for (candidate, progress) in candidates {
                let calls_left = self
                    .db()
                    .graphs()
                    .budget_remaining(&candidate.graph.id)
                    .await?
                    .values()
                    .map(|calls| as_count(*calls))
                    .sum();
                graphs.push(BriefGraph {
                    calls_left,
                    candidate,
                    progress,
                });
            }
            let entries = self
                .db()
                .session_documents()
                .load_session_document_tail(session_id)
                .await?
                .entries;
            let worktrees = self
                .db()
                .task_worktrees()
                .list_task_worktrees(session_id)
                .await?
                .len();

            Ok::<_, DbError>((graphs, entries, worktrees))
        }
        .await
        .map_err(|error| error.to_string())?;
        let agents = self
            .agent_profile_catalog_client()
            .list_summaries(folder.to_path_buf())
            .await;

        Ok(BriefSources {
            agents,
            entries,
            graphs,
            is_partial: snapshot.is_partial(),
            omitted_graphs,
            orchestration,
            waiting,
            worktrees,
            writers: self.graph_resources.writer_use(),
        })
    }
}

/// One graph as the brief shows it: its nodes in declaration order, with
/// the waits the inspector shows.
fn brief_graph(graph: BriefGraph) -> OrchestratorBriefGraph {
    let BriefGraph {
        calls_left,
        candidate,
        progress,
    } = graph;
    // Matched by identity: a node the definition does not hold, as after
    // an expansion the snapshot read late, shows without its definition.
    let nodes = progress
        .nodes
        .iter()
        .map(|node| {
            let definition = candidate
                .graph
                .nodes
                .iter()
                .find(|definition| definition.id == node.node_id);
            let waits = brief_wait_labels(node);

            OrchestratorBriefNode {
                agent: definition.map(|definition| definition.definition.id.clone()),
                environment: definition
                    .map(|definition| environment_word(&definition.env_id).to_string()),
                error: node.last_error.as_deref().map(redacted_error),
                id: node.node_id.clone(),
                parent: definition.and_then(|definition| definition.parent_id.clone()),
                status: node_status_word(node.status).to_string(),
                waiting: (!waits.is_empty()).then(|| waits.join("; ")),
            }
        })
        .collect();

    OrchestratorBriefGraph {
        calls_left,
        handle: candidate.handle(),
        is_settled: matches!(
            progress.status,
            ExecutionGraphStatus::Completed | ExecutionGraphStatus::Cancelled
        ),
        name: candidate.name(),
        nodes,
        omitted_nodes: 0,
        revision: progress.revision.get(),
        status: graph_status_word(progress.status).to_string(),
    }
}

/// Why `node` waits, as the inspector words it, except that a worktree
/// conflict, whose host text names graphs by their internal identities, is
/// described without them.
fn brief_wait_labels(node: &GraphNodeProgress) -> Vec<String> {
    let mut node = node.clone();
    for reason in &mut node.blocked {
        if let GraphBlockedReason::WorktreeConflict(text) = reason {
            *text = WORKTREE_CONFLICT_WAIT.to_string();
        }
    }

    blocked_reason_labels(&node)
}

/// How the brief words a node's worktree conflict.
const WORKTREE_CONFLICT_WAIT: &str =
    "Its standalone worktree conflicts with another of the session's; the inspector names both";

/// Placeholder for text the brief withholds from a node error.
const REDACTED: &str = "[redacted]";

/// `error` without what a node error must not carry into a prompt: absolute
/// home-directory paths are shortened to `~`, and words that look like a
/// credential, or follow a key named like one, are withheld.
fn redacted_error(error: &str) -> String {
    let mut previous_names_secret = false;
    let mut redacted_error = String::with_capacity(error.len());
    for piece in error.split_inclusive(char::is_whitespace) {
        let word = piece.trim_end();
        let space = &piece[word.len()..];
        let redacted = if previous_names_secret || looks_like_credential(word) {
            REDACTED.to_string()
        } else if let Some((key, _)) = word.split_once(['=', ':'])
            && names_secret(key)
            && word.len() > key.len() + 1
        {
            format!("{}{REDACTED}", &word[..=key.len()])
        } else {
            without_home_directory(word)
        };
        previous_names_secret = names_secret(word.trim_end_matches(':'))
            && (word.ends_with(':') || word.eq_ignore_ascii_case("bearer"));

        redacted_error.push_str(&redacted);
        redacted_error.push_str(space);
    }

    redacted_error
}

/// Whether `key` names a credential, such as `token` or `API_KEY`.
fn names_secret(key: &str) -> bool {
    let key = key.to_ascii_lowercase();

    [
        "token",
        "secret",
        "password",
        "passwd",
        "api_key",
        "apikey",
        "bearer",
        "authorization",
    ]
    .iter()
    .any(|name| key.ends_with(name))
}

/// Whether `word` has the shape of a provider or forge credential.
fn looks_like_credential(word: &str) -> bool {
    let word = word.trim_matches(|character: char| !character.is_ascii_alphanumeric());
    let prefixed = [
        "sk-",
        "sk_",
        "ghp_",
        "gho_",
        "ghs_",
        "ghu_",
        "github_pat_",
        "glpat-",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "AIza",
    ]
    .iter()
    .any(|prefix| word.starts_with(prefix) && word.len() >= prefix.len() + 12);
    let opaque = word.len() >= 32
        && word.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
        })
        && word.chars().any(|character| character.is_ascii_digit())
        && word
            .chars()
            .any(|character| character.is_ascii_alphabetic());

    prefixed || opaque
}

/// `word` with any absolute home-directory path shortened to `~`.
fn without_home_directory(word: &str) -> String {
    for root in ["/Users/", "/home/", "\\Users\\"] {
        if let Some(start) = word.find(root) {
            let after = &word[start + root.len()..];
            let rest = after.find(['/', '\\']).map_or("", |end| &after[end..]);

            return format!("{}~{rest}", &word[..start]);
        }
    }

    word.to_string()
}

/// Who wrote a document entry, naming a node by its graph's handle when
/// the brief lists that graph.
fn note_author(author: &SessionDocumentAuthor, handles: &BTreeMap<String, String>) -> String {
    match author {
        SessionDocumentAuthor::GraphNode {
            graph_id, node_id, ..
        } => match handles.get(graph_id) {
            Some(handle) => format!("node {node_id} of {handle}"),
            None => format!("node {node_id} of an unlisted graph"),
        },
        other => other.label(),
    }
}

/// Where a node works, in the brief's words.
fn environment_word(env_id: &EnvId) -> &'static str {
    match env_id {
        EnvId::SessionWorktree(_) => "session worktree",
        EnvId::TaskWorktree(_) => "own worktree",
    }
}

/// A graph's status, in the brief's words.
fn graph_status_word(status: ExecutionGraphStatus) -> &'static str {
    match status {
        ExecutionGraphStatus::Running => "running",
        ExecutionGraphStatus::Blocked => "blocked",
        ExecutionGraphStatus::Paused => "paused",
        ExecutionGraphStatus::Completed => "completed",
        ExecutionGraphStatus::Failed => "failed",
        ExecutionGraphStatus::Cancelled => "cancelled",
    }
}

/// A node's status, in the brief's words.
fn node_status_word(status: GraphNodeStatus) -> &'static str {
    match status {
        GraphNodeStatus::Pending => "pending",
        GraphNodeStatus::Queued => "queued",
        GraphNodeStatus::Running => "running",
        GraphNodeStatus::AwaitingAnswers => "awaiting_answers",
        GraphNodeStatus::Succeeded => "succeeded",
        GraphNodeStatus::Failed => "failed",
        GraphNodeStatus::Cancelled => "cancelled",
        GraphNodeStatus::Withdrawn => "withdrawn",
    }
}

/// `value` as a brief count.
fn as_count(value: usize) -> u64 {
    u64::try_from(value).unwrap_or(u64::MAX)
}

#[cfg(test)]
#[path = "orchestrator_brief_test.rs"]
pub(crate) mod tests;
