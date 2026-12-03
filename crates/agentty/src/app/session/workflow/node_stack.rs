//! Linking the open pull requests of a session's node chains into GitHub
//! stacks, after each publishing run of a session that may publish.
//!
//! [`ag_session::node_stacks`] reads the chains from each graph's shape. A
//! chain is offered to the forge only once one of its members has neither a
//! stack number nor the [`STACK_LINK_KEY`] in its follow-up ledger, which is
//! when a dependent's pull request opened on top of it. The pull requests
//! already target one another's branches, as the host set them when it
//! opened each one, so a link that is not made changes nothing about them:
//! publishing never waits for it, and the chat says once per session and
//! kind of reason how to link them by hand. A forge without stacks is never
//! asked.

use std::collections::HashMap;

use ag_forge::{ForgeRemote, LinkStackInput, StackLinkOutcome, StackUnavailable};
use ag_session::{
    ExecutionGraph, ForgeKind, NodePullRequest, STACK_LINK_KEY, StackMember, TaskWorktreeId,
    node_stacks, records_in_graph_order, stack_unavailable_key, stack_unavailable_notice,
};
use ag_store::{NODE_FOLLOW_UP_KEYS_MAX, NodeFollowUpLedger};
use tracing::warn;

use super::node_forge::write_node_notice;
use super::session_folder;
use crate::app::{AppServices, SessionError, SessionManager};

impl SessionManager {
    /// Links each chain of `session_id`'s node pull requests that gained a
    /// member into a GitHub stack, once the session may publish to GitHub.
    /// A step that fails is logged and tried again by a later run.
    pub(crate) async fn link_node_stacks(services: &AppServices, session_id: &str) {
        let chains = match Self::node_stack_chains(services, session_id).await {
            Ok(chains) => chains,
            Err(error) => {
                warn!(session_id, %error, "Reading the stacks of node pull requests failed");

                return;
            }
        };
        let Some((remote, records, chains)) = chains else {
            return;
        };
        for chain in chains {
            if let Err(error) = link_node_stack(services, &remote, &records, &chain).await {
                warn!(session_id, %error, "Linking node pull requests into a stack failed");
            }
        }
    }

    /// Reads the repository of `session_id`, its node pull requests, and the
    /// chains of their records bottom to top, graph by graph, or nothing
    /// while the session may not publish. Only chains of pull requests on
    /// GitHub are kept: a forge without stacks is never asked.
    async fn node_stack_chains(
        services: &AppServices,
        session_id: &str,
    ) -> Result<Option<StackChains>, SessionError> {
        let Ok((_, _, remote)) = Self::session_publish_stage(services, session_id).await? else {
            return Ok(None);
        };
        let remote =
            remote.with_command_working_directory(session_folder(services.base_path(), session_id));
        let records = services
            .db()
            .node_pull_requests()
            .list_node_pull_requests(session_id)
            .await?;
        let mut graph_ids = Vec::new();
        for record in &records {
            if !graph_ids.contains(&record.graph_id) {
                graph_ids.push(record.graph_id.clone());
            }
        }
        let mut chains = Vec::new();
        for graph_id in &graph_ids {
            if let Some(graph) = latest_graph(services, graph_id).await? {
                chains.extend(graph_chains(&graph, &records));
            }
        }

        Ok(Some((remote, records, chains)))
    }
}

/// The repository to link on, every latest record of the session, and the
/// chains to consider, each its records bottom to top.
type StackChains = (ForgeRemote, Vec<NodePullRequest>, Vec<Vec<NodePullRequest>>);

/// The latest revision of graph `graph_id`, if it still exists.
async fn latest_graph(
    services: &AppServices,
    graph_id: &str,
) -> Result<Option<ExecutionGraph>, SessionError> {
    let graphs = services.db().graphs();
    let Some(progress) = graphs.progress(graph_id).await? else {
        return Ok(None);
    };

    Ok(graphs.load_graph(graph_id, Some(progress.revision)).await?)
}

/// The chains of `graph`'s records among `records`, each bottom to top.
fn graph_chains(graph: &ExecutionGraph, records: &[NodePullRequest]) -> Vec<Vec<NodePullRequest>> {
    let ordered = records_in_graph_order(graph, records);
    let members = ordered
        .iter()
        .map(|record| StackMember::of(record))
        .collect::<Vec<_>>();
    let by_worktree = ordered
        .iter()
        .map(|record| (&record.worktree, *record))
        .collect::<HashMap<&TaskWorktreeId, &NodePullRequest>>();

    node_stacks(&members)
        .into_iter()
        .map(|stack| {
            stack
                .members
                .iter()
                .filter_map(|worktree| by_worktree.get(worktree).map(|record| (*record).clone()))
                .collect::<Vec<_>>()
        })
        .filter(|chain| {
            chain
                .iter()
                .all(|record| record.forge_kind == Some(ForgeKind::GitHub))
        })
        .collect()
}

/// Links `chain`, bottom to top, when one of its members gained it: has
/// neither a stack number nor the link key. A stack number the forge
/// answers, or one a member already holds, is stored on each member; a link
/// without one, or one the forge did not make, is kept in each member's
/// ledger so the same chain is not offered again, and the second is said in
/// the chat once per session and kind of reason among `session_records`.
async fn link_node_stack(
    services: &AppServices,
    remote: &ForgeRemote,
    session_records: &[NodePullRequest],
    chain: &[NodePullRequest],
) -> Result<(), SessionError> {
    let mut ledgers = Vec::with_capacity(chain.len());
    for record in chain {
        ledgers.push(ledger_of(services, record).await?);
    }
    let gained = chain
        .iter()
        .zip(&ledgers)
        .any(|(record, ledger)| record.stack_number.is_none() && !holds(ledger, STACK_LINK_KEY));
    let (Some(bottom), true) = (chain.first(), gained) else {
        return Ok(());
    };
    let input = LinkStackInput {
        base_branch: bottom.base_branch.clone(),
        display_ids: chain
            .iter()
            .filter_map(|record| record.display_id.clone())
            .collect(),
    };
    let outcome = match services
        .review_request_client()
        .link_stack(remote.clone(), input)
        .await
    {
        Ok(outcome) => outcome,
        Err(error) => {
            let error_detail = error.detail_message();
            warn!(
                error = error_detail,
                "Linking node pull requests into a stack failed"
            );

            return Ok(());
        }
    };
    let reason = match outcome {
        StackLinkOutcome::Linked { stack_number } => {
            let number =
                stack_number.or_else(|| chain.iter().find_map(|record| record.stack_number));
            if let Some(number) = number {
                return record_stack(services, chain, number).await;
            }
            None
        }
        StackLinkOutcome::Unavailable(reason) => Some(reason),
    };
    let notice = match &reason {
        Some(reason) => untold(services, session_records, reason).await?,
        None => None,
    };
    let kept_notice = mark_offered(services, chain, &ledgers, notice.as_deref()).await?;
    if let (Some(reason), true) = (&reason, kept_notice) {
        // Told only after a ledger that keeps it was stored, so a later run
        // never repeats it.
        let urls = chain
            .iter()
            .filter_map(|record| record.web_url.as_deref())
            .collect::<Vec<_>>();
        let detail = stack_unavailable_notice(reason, &bottom.base_branch, &urls);
        write_node_notice(services, &bottom.worktree, &detail);
    }

    Ok(())
}

/// Stores `number` on every member of `chain` whose pull request is still
/// the open latest generation.
async fn record_stack(
    services: &AppServices,
    chain: &[NodePullRequest],
    number: u64,
) -> Result<(), SessionError> {
    let records = services.db().node_pull_requests();
    for record in chain {
        records
            .record_node_pull_request_stack(&record.worktree, record.generation, Some(number))
            .await?;
    }

    Ok(())
}

/// The key of `reason` when no record of the session keeps it yet, so the
/// chat has not been told; `None` once it has.
async fn untold(
    services: &AppServices,
    session_records: &[NodePullRequest],
    reason: &StackUnavailable,
) -> Result<Option<String>, SessionError> {
    let key = stack_unavailable_key(reason);
    for record in session_records {
        if holds(&ledger_of(services, record).await?, &key) {
            return Ok(None);
        }
    }

    Ok(Some(key))
}

/// Adds the link key, and `notice_key` when given, to the ledger of every
/// member of `chain`, each moved from the ledger read before the link, and
/// returns whether a ledger that now keeps `notice_key` was stored. A ledger
/// another caller moved meanwhile, or one without room, is left as it is:
/// its member is offered again by a later run.
async fn mark_offered(
    services: &AppServices,
    chain: &[NodePullRequest],
    ledgers: &[NodeFollowUpLedger],
    notice_key: Option<&str>,
) -> Result<bool, SessionError> {
    let records = services.db().node_pull_requests();
    let mut kept_notice = false;
    for (record, ledger) in chain.iter().zip(ledgers) {
        let mut next = ledger.clone();
        for key in std::iter::once(STACK_LINK_KEY).chain(notice_key) {
            if !holds(&next, key) {
                next.handled_keys.push(key.to_string());
            }
        }
        if next == *ledger || next.handled_keys.len() > NODE_FOLLOW_UP_KEYS_MAX {
            continue;
        }
        let stored = records
            .record_node_follow_up(&record.worktree, record.generation, ledger, &next)
            .await?;
        kept_notice |= stored && notice_key.is_some();
    }

    Ok(kept_notice)
}

/// The follow-up ledger of `record`'s generation, empty when it has none.
async fn ledger_of(
    services: &AppServices,
    record: &NodePullRequest,
) -> Result<NodeFollowUpLedger, SessionError> {
    Ok(services
        .db()
        .node_pull_requests()
        .load_node_follow_up(&record.worktree, record.generation)
        .await?
        .unwrap_or_default())
}

/// Whether `ledger` keeps `key`.
fn holds(ledger: &NodeFollowUpLedger, key: &str) -> bool {
    ledger.handled_keys.iter().any(|held| held == key)
}

#[cfg(test)]
#[path = "node_stack_test.rs"]
mod tests;
