//! Keyboard routing for the snapshot-bound graph inspector. Proposals are
//! read-only here; chat replies act on them.

use ag_session::GraphNodeContinuation;
use crossterm::event::{KeyCode, KeyEvent};

use super::input_key::{self, InputCapabilities};
use crate::app::App;
use crate::app::graph_view::GraphViewAction;
use crate::domain::input::InputState;
use crate::presentation::app_mode::AppMode;
use crate::presentation::execution_graph::{
    GraphEditKind, GraphEditor, GraphView, plain_node_name, withdrawal_notice,
};
use crate::presentation::session_document::SessionDocumentRestore;
use crate::runtime::EventResult;

/// What `O` says in a session that never orchestrated its graphs.
const NO_ORCHESTRATOR: &str =
    "No orchestrator to switch: a session gets one when it approves its first graph proposal";

pub(crate) async fn handle(app: &mut App, key: KeyEvent) -> EventResult {
    let AppMode::ExecutionGraph(mut view) = std::mem::replace(&mut app.mode, AppMode::List) else {
        return EventResult::Continue;
    };
    if view.editor.is_none() && matches!(key.code, KeyCode::Esc | KeyCode::Char('q')) {
        app.mode = view.restore.into_view_mode();

        return EventResult::Continue;
    }
    let selection = (
        view.selected_graph,
        view.selected_node,
        view.selected_output,
        view.scroll,
    );
    match resolve_key(&mut view, key) {
        GraphKeyAction::Refresh => {
            view.notice = match app.load_graph_view(&mut view).await {
                Ok(()) => "View refreshed".into(),
                Err(error) => {
                    (
                        view.selected_graph,
                        view.selected_node,
                        view.selected_output,
                        view.scroll,
                    ) = selection;

                    error
                }
            };
        }
        GraphKeyAction::Submit(action) => {
            let admitted = AdmittedAction::of(&action, &view);
            let result = app.apply_graph_view_action(&view, action).await;
            if let Err(error) = &result
                && let Some(editor) = &mut view.editor
                && editor.kind == GraphEditKind::ReclaimSpace
            {
                // The listing stays what the user confirms.
                view.notice.clone_from(error);
            } else if let Err(error) = &result
                && let Some(editor) = &mut view.editor
            {
                editor.needs_reconciliation = true;
                view.notice =
                    format!("Draft retained. {error} Ctrl+r to reconcile; Esc to discard.");
            } else {
                view.editor = None;
                let refresh = app.load_graph_view(&mut view).await;
                view.notice = match (result, refresh) {
                    (Err(error), _) | (_, Err(error)) => error,
                    _ => admitted.notice(&view),
                };
            }
        }
        GraphKeyAction::SwitchOrchestrator(is_enabled) => {
            let result = app.switch_orchestrator(&view, is_enabled).await;
            let refresh = app.load_graph_view(&mut view).await;
            view.notice = match (result, refresh) {
                (Err(error), _) | (_, Err(error)) => error,
                _ if is_enabled => "Orchestrator on".into(),
                _ => "Orchestrator off".into(),
            };
        }
        GraphKeyAction::OfferReclaim => app.start_reclaim_offer(&mut view),
        GraphKeyAction::OpenPullRequest => {
            view.notice = app.open_node_pull_request(&view).await;
        }
        GraphKeyAction::AskPublishConsent => {
            app.open_node_publish_consent_from_graph(view).await;

            return EventResult::Continue;
        }
        GraphKeyAction::OpenDocument => {
            app.open_session_document(SessionDocumentRestore::Graph(view))
                .await;

            return EventResult::Continue;
        }
        GraphKeyAction::Reconcile => {
            view.notice = match app.reconcile_graph_editor(&mut view).await {
                Ok(()) => {
                    "Draft reconciled. Inspect the refreshed snapshot, then Enter to submit.".into()
                }
                Err(error) => error,
            };
        }
        GraphKeyAction::None => {}
    }
    app.mode = AppMode::ExecutionGraph(view);

    EventResult::Continue
}

enum GraphKeyAction {
    None,
    /// Asks whether to publish the session's node branches, which the
    /// inspector offers while its worktrees wait for that decision.
    AskPublishConsent,
    /// Lists the ignored worktree directories the user may free.
    OfferReclaim,
    /// Opens the session notes panel, which restores this inspector.
    OpenDocument,
    /// Opens the selected node's pull request in the browser, when the
    /// remote vouches for its address.
    OpenPullRequest,
    Reconcile,
    Refresh,
    Submit(GraphViewAction),
    /// Switches the session's orchestrator on (`true`) or off.
    SwitchOrchestrator(bool),
}

/// An admitted action whose notice names the node it acted on.
enum AdmittedAction {
    /// The running node that was asked to stop.
    CancelNode(String),
    /// The parked node whose worktree went.
    DiscardWorktree(String),
    Other,
    /// The listed ignored directories being freed.
    ReclaimSpace,
    /// The node whose withdrawal may also have taken its dependents.
    Withdraw(String),
}

impl AdmittedAction {
    /// Captures the node `action` applies to in `view` before it runs.
    fn of(action: &GraphViewAction, view: &GraphView) -> Self {
        match (action, view.node()) {
            (GraphViewAction::CancelNode, Some(node)) => Self::CancelNode(node.node_id.clone()),
            (GraphViewAction::DiscardWorktree { .. }, Some(node)) => {
                Self::DiscardWorktree(node.node_id.clone())
            }
            (GraphViewAction::Withdraw, Some(node)) => Self::Withdraw(node.node_id.clone()),
            (GraphViewAction::ReclaimSpace, _) => Self::ReclaimSpace,
            _ => Self::Other,
        }
    }

    /// What the inspector says once the action was admitted, read from the
    /// refreshed `view`: every node a withdrawal took with it, or that the
    /// rest of the graph keeps running while a node stops.
    fn notice(&self, view: &GraphView) -> String {
        match self {
            Self::CancelNode(node_id) => format!(
                "Stopping node {node_id}; the rest of the graph keeps running. Refresh to inspect \
                 progress."
            ),
            Self::DiscardWorktree(node_id) => {
                format!("Discarding the worktree of node {node_id}; the chat says how it ends.")
            }
            Self::Other => "Action admitted. Refresh to inspect progress.".into(),
            Self::ReclaimSpace => "Freeing the listed directories; the chat says what went.".into(),
            Self::Withdraw(node_id) => withdrawal_notice(
                view.graph(),
                view.progress.as_ref(),
                node_id,
                plain_node_name,
            ),
        }
    }
}

/// Resolves navigation and editing without database or terminal access.
fn resolve_key(view: &mut GraphView, key: KeyEvent) -> GraphKeyAction {
    if view.editor.is_some() {
        return resolve_editor_key(view, key);
    }
    if matches!(key.code, KeyCode::Char(_)) && !input_key::is_insertable_char_key(key) {
        return GraphKeyAction::None;
    }
    match key.code {
        KeyCode::Char('p') if view.proposal.is_some() => {
            view.is_proposal_selected = true;
            view.scroll = 0;
            return GraphKeyAction::Refresh;
        }
        KeyCode::Char('r') => return GraphKeyAction::Refresh,
        KeyCode::Char('N') => return GraphKeyAction::OpenDocument,
        KeyCode::Char('v') => return GraphKeyAction::OpenPullRequest,
        KeyCode::Char('P') => return GraphKeyAction::AskPublishConsent,
        KeyCode::Char('[' | ']') if !view.graphs.is_empty() => {
            view.is_proposal_selected = false;
            let count = view.graphs.len();
            view.selected_graph = if key.code == KeyCode::Char(']') {
                (view.selected_graph + 1) % count
            } else {
                (view.selected_graph + count - 1) % count
            };
            view.selected_node = 0;
            view.selects_first_node = true;
            view.selected_output = 0;
            view.scroll = 0;

            return GraphKeyAction::Refresh;
        }
        KeyCode::Char('j' | 'k') | KeyCode::Down | KeyCode::Up => {
            let forward = matches!(key.code, KeyCode::Down | KeyCode::Char('j'));
            if let Some(node) = view.adjacent_node(forward) {
                view.selected_node = node;
                view.selected_output = 0;
                view.scroll = 0;

                return GraphKeyAction::Refresh;
            }
        }
        KeyCode::Char('o') if !view.outputs.is_empty() => {
            view.selected_output = (view.selected_output + 1) % view.outputs.len();
            view.scroll = 0;
        }
        KeyCode::Char('J') | KeyCode::PageDown => view.scroll = view.scroll.saturating_add(5),
        KeyCode::Char('K') | KeyCode::PageUp => view.scroll = view.scroll.saturating_sub(5),
        KeyCode::Home => view.scroll = 0,
        KeyCode::Char('a') if view.can_accept() => {
            return GraphKeyAction::Submit(GraphViewAction::Accept);
        }
        KeyCode::Char('t') if view.can_retry() => {
            return GraphKeyAction::Submit(GraphViewAction::Continue(GraphNodeContinuation::Retry));
        }
        KeyCode::Char('d') if view.can_withdraw() => {
            // A withdrawal that takes more than the node, or completes the
            // graph, asks first; one pending node among others goes at once.
            if view
                .withdrawal_preview()
                .is_some_and(|preview| preview.needs_confirmation())
            {
                open_editor(view, GraphEditKind::Withdraw);

                return GraphKeyAction::None;
            }

            return GraphKeyAction::Submit(GraphViewAction::Withdraw);
        }
        KeyCode::Char('d') if view.can_discard_worktree() => {
            // Work that exists nowhere else asks first.
            if view
                .kept_worktree
                .as_ref()
                .is_some_and(|kept| kept.holds_commits || kept.holds_uncommitted)
            {
                open_editor(view, GraphEditKind::DiscardWorktree);

                return GraphKeyAction::None;
            }

            return GraphKeyAction::Submit(GraphViewAction::DiscardWorktree { confirmed: false });
        }
        KeyCode::Char('c') if view.can_cancel_node() => {
            open_editor(view, GraphEditKind::CancelNode);
        }
        KeyCode::Char('e') if view.can_continue() => open_editor(view, GraphEditKind::Reply),
        KeyCode::Char('x') if view.can_cancel() => open_editor(view, GraphEditKind::Cancel),
        KeyCode::Char('b') if view.can_extend_budget() => {
            open_editor(view, GraphEditKind::ExtendBudget);
        }
        KeyCode::Char('b') if view.can_extend_pool() => {
            open_editor(view, GraphEditKind::ExtendPool);
        }
        KeyCode::Char('s') if view.can_resume() => {
            return GraphKeyAction::Submit(GraphViewAction::Resume);
        }
        KeyCode::Char('O') => {
            let Some(is_orchestrating) = view.is_orchestrating else {
                view.notice = NO_ORCHESTRATOR.into();

                return GraphKeyAction::None;
            };

            return GraphKeyAction::SwitchOrchestrator(!is_orchestrating);
        }
        KeyCode::Char('f') if view.can_offer_reclaim() => return GraphKeyAction::OfferReclaim,
        _ => {}
    }

    GraphKeyAction::None
}

fn open_editor(view: &mut GraphView, kind: GraphEditKind) {
    view.notice.clear();
    view.notice_scroll = 0;
    view.editor = Some(GraphEditor {
        input: InputState::default(),
        kind,
        needs_reconciliation: false,
    });
}

fn resolve_editor_key(view: &mut GraphView, key: KeyEvent) -> GraphKeyAction {
    match key.code {
        KeyCode::PageDown => {
            view.notice_scroll = view.notice_scroll.saturating_add(1);

            return GraphKeyAction::None;
        }
        KeyCode::PageUp => {
            view.notice_scroll = view.notice_scroll.saturating_sub(1);

            return GraphKeyAction::None;
        }
        _ => view.notice_scroll = 0,
    }
    if key.code == KeyCode::Esc {
        view.editor = None;

        return GraphKeyAction::None;
    }
    if view
        .editor
        .as_ref()
        .is_some_and(|editor| editor.needs_reconciliation)
    {
        if input_key::is_control_key(key) && key.code == KeyCode::Char('r') {
            return GraphKeyAction::Reconcile;
        }
        if input_key::is_enter_key(key.code) && !input_key::should_insert_newline(key) {
            view.notice =
                "Draft retained. Ctrl+r to reconcile before submitting; Esc to discard.".into();

            return GraphKeyAction::None;
        }
    }
    if input_key::is_enter_key(key.code) && !input_key::should_insert_newline(key) {
        if view.editor.is_none() {
            return GraphKeyAction::None;
        }

        return match App::graph_editor_action(view) {
            Ok(action) => GraphKeyAction::Submit(action),
            Err(error) => {
                view.notice = error;
                GraphKeyAction::None
            }
        };
    }
    if let Some(command) = input_key::command_for_key(key, InputCapabilities::MULTILINE)
        && let Some(editor) = &mut view.editor
    {
        editor.input.apply(command);
    }

    GraphKeyAction::None
}

#[cfg(test)]
#[path = "execution_graph_test.rs"]
mod tests;
