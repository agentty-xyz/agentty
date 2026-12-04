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

use ag_forge::{ForgeRemote, LinkStackInput, StackLinkOutcome};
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
        Self::link_chains(services, session_id, None).await;
    }

    /// Links the chain of `session_id`'s node pull requests that starts with
    /// the worktree `moved`, whose pull request is now on `base_branch`, again
    /// as the forge needs it when the pull request below it merged, in place
    /// of the stack the chain was in. Best effort: a link that is not made
    /// leaves the pull requests on the bases they have.
    pub(crate) async fn relink_node_stack(
        services: &AppServices,
        session_id: &str,
        moved: (&TaskWorktreeId, &str),
    ) {
        Self::link_chains(services, session_id, Some(moved)).await;
    }

    /// Links the chains [`Self::link_node_stacks`] links, and links the chain
    /// that starts with the worktree of `moved` whether or not it gained a
    /// member, on the branch `moved` names.
    async fn link_chains(
        services: &AppServices,
        session_id: &str,
        moved: Option<(&TaskWorktreeId, &str)>,
    ) {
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
        for mut chain in chains {
            let moved_base = moved.filter(|(worktree, _)| {
                chain
                    .first()
                    .is_some_and(|first| first.worktree == **worktree)
            });
            if let (Some((_, base_branch)), Some(first)) = (moved_base, chain.first_mut()) {
                first.base_branch = base_branch.to_string();
            }
            let link = link_node_stack(services, &remote, &records, &chain, moved_base.is_some());
            if let Err(error) = link.await {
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
        let Ok((_, _, remote, _)) = Self::session_publish_stage(services, session_id).await? else {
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
/// neither a stack number nor the link key, or when `is_forced`. A stack number
/// the forge answers, or one a member already holds, is stored on each member;
/// a link without one, or one the forge did not make, is kept in each member's
/// ledger so the same chain is not offered again, and the second is said in
/// the chat once per session and kind of reason among `session_records`.
async fn link_node_stack(
    services: &AppServices,
    remote: &ForgeRemote,
    session_records: &[NodePullRequest],
    chain: &[NodePullRequest],
    is_forced: bool,
) -> Result<(), SessionError> {
    let mut ledgers = Vec::with_capacity(chain.len());
    for record in chain {
        ledgers.push(ledger_of(services, record).await?);
    }
    let gained = is_forced
        || chain.iter().zip(&ledgers).any(|(record, ledger)| {
            record.stack_number.is_none() && !holds(ledger, STACK_LINK_KEY)
        });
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
            warn!(error = error_detail, "Linking a node stack failed");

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
    let unavailable_key = reason.as_ref().map(stack_unavailable_key);
    let notice_due = match &unavailable_key {
        Some(key) => !is_told(services, session_records, key).await?,
        None => false,
    };
    let kept_key = mark_offered(services, chain, &ledgers, unavailable_key.as_deref()).await?;
    if let (Some(reason), true) = (&reason, notice_due && kept_key) {
        // Told only after a ledger that keeps it was stored, so a later run
        // never repeats it. The addresses are the ones the remote composes,
        // never ones the forge answered.
        let urls = chain
            .iter()
            .filter_map(|record| remote.review_request_url(record.display_id.as_deref()?))
            .collect::<Vec<_>>();
        let urls = urls.iter().map(String::as_str).collect::<Vec<_>>();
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

/// Whether a latest record of the session keeps `key`, so the chat was told
/// of its reason. Only latest generations are read: once every record that
/// kept it moved to a later generation, the chat may be told again.
async fn is_told(
    services: &AppServices,
    session_records: &[NodePullRequest],
    key: &str,
) -> Result<bool, SessionError> {
    for record in session_records {
        if holds(&ledger_of(services, record).await?, key) {
            return Ok(true);
        }
    }

    Ok(false)
}

/// Adds the link key, and `unavailable_key` when given and there is room
/// for both, to the ledger of every member of `chain`, each moved from the
/// ledger read before the link, and returns whether a ledger that now keeps
/// `unavailable_key` was stored. A ledger another caller moved meanwhile,
/// or one without room even for the link key, is left as it is: its member
/// is offered again by a later run.
async fn mark_offered(
    services: &AppServices,
    chain: &[NodePullRequest],
    ledgers: &[NodeFollowUpLedger],
    unavailable_key: Option<&str>,
) -> Result<bool, SessionError> {
    let records = services.db().node_pull_requests();
    let mut kept_key = false;
    for (record, ledger) in chain.iter().zip(ledgers) {
        let with_link = with_key(ledger, STACK_LINK_KEY);
        let with_both = unavailable_key
            .map(|key| with_key(&with_link, key))
            .filter(|next| next.handled_keys.len() <= NODE_FOLLOW_UP_KEYS_MAX);
        let keeps_key = with_both.is_some();
        let next = with_both.unwrap_or(with_link);
        if next == *ledger || next.handled_keys.len() > NODE_FOLLOW_UP_KEYS_MAX {
            continue;
        }
        let stored = records
            .record_node_follow_up(&record.worktree, record.generation, ledger, &next)
            .await?;
        kept_key |= stored && keeps_key;
    }

    Ok(kept_key)
}

/// `ledger` with `key` added unless it holds it already.
fn with_key(ledger: &NodeFollowUpLedger, key: &str) -> NodeFollowUpLedger {
    let mut next = ledger.clone();
    if !holds(&next, key) {
        next.handled_keys.push(key.to_string());
    }

    next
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
