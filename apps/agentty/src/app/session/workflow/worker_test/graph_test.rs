//! Execution-graph task tests for review gating, cancellation, question
//! routing, and node settlement on the session worker.

use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use ag_contracts::{
    AgentError, CommandScope, HostCacheSharing, MockAgentChannel, MockSessionCommandClient,
    PermissionMode, ProviderCallBudget, SessionCommandOutput, TurnNotice,
};
use ag_git::{DiffStats, GitError, MockGitClient};
use ag_protocol::QuestionItem;
use ag_session::{
    EnvId, ExecutionGraph, GraphNodeStatus, GraphPostProcessing, GraphWorkspaceAccess,
    SESSION_DOCUMENT_NOTE_MAX_BYTES, SessionDocumentAuthor, TaskAttemptStatus, TaskWorktreeId,
};
use ag_store::{MockGraphRepository, SessionMessageRow};
use ag_worker::{
    GraphEnvLocation, GraphRunRequest, MockRunClient, ScheduledWork, SessionRunClient, WorkerHost,
};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::super::{
    ScheduledSessionCommand, SessionCommand, SessionWorkerContext, SessionWorkerHost,
    SessionWorkerService,
};
use super::support::{
    mock_fs_client_with_existing_directories, queue_helper_context, successful_turn_result,
    test_graph_resources,
};
use crate::app::AppEvent;
use crate::app::execution_graph::tests::{claimed_dispatch, graph, run_request, task_operation_id};
use crate::app::service::MockSessionRunFactory;
use crate::app::session::workflow::graph_turn::{GraphTaskCommand, GraphTaskCompletion};
use crate::app::session::workflow::task::SessionTaskService;
use crate::domain::session::Status;
use crate::domain::session_message::SessionMessage;
use crate::infra::db::TaskAgentTurnMetadata;

#[tokio::test]
async fn selected_graph_writers_wait_for_background_reviews_before_running() {
    // Arrange
    let context = graph_context("readonly").await;
    let (mut task, receiver) = graph_task_fixture(&context, "readonly").await;
    let resources = test_graph_resources();
    task.resources = resources.clone();
    let background = resources.background_readers(&task.request.dispatch.node.env_id);
    let review = background.clone().read_owned().await;
    let environment = resources.environment(&task.request.dispatch.node.env_id);
    let host = SessionWorkerHost {
        context,
        graph_resources: resources,
        graph_wake: tokio::sync::watch::channel(0).0,
        message_traces: Arc::default(),
        run_client: Arc::new(MockRunClient::new()),
        steerable_turn: Arc::default(),
        steering_deliveries: Arc::default(),
        work_hold: crate::app::service::WorkHold::default(),
    };
    let work = host.execute(ScheduledWork::Command(ScheduledSessionCommand::immediate(
        SessionCommand::RunGraphTask(Box::new(task)),
    )));
    tokio::pin!(work);

    // Act
    let waiting = tokio::select! {
        biased;
        () = &mut work => false,
        () = std::future::ready(()) => true,
    };

    // Assert: selecting a graph writer waits without blocking ordinary sync.
    assert!(waiting);
    assert!(environment.clone().try_write_owned().is_ok());
    // The running graph turn owns its own conversation, so queued chat
    // cannot be steered into it.
    assert!(!host.steerable_turn.load(Ordering::Acquire));
    drop(review);
    work.await;
    receiver
        .await
        .expect("completion")
        .expect("successful task");
    assert!(environment.try_write_owned().is_ok());
    assert!(background.try_write_owned().is_ok());
}

#[tokio::test]
async fn graph_gate_waits_cancel_and_release_partial_leases_without_provider_work() {
    for wait_for_background in [false, true] {
        // Arrange
        let context = graph_context("wait-canceled").await;
        let (task, receiver) = graph_task_fixture(&context, "wait-canceled").await;
        let cancellation = task.cancellation.clone();
        let resources = task.resources.clone();
        let background = resources.background_readers(&task.request.dispatch.node.env_id);
        let environment = resources.environment(&task.request.dispatch.node.env_id);
        let (review, ordinary_writer) = if wait_for_background {
            (Some(background.clone().read_owned().await), None)
        } else {
            (None, Some(environment.clone().write_owned().await))
        };
        let execution = task.request.dispatch.record.execution.clone();
        let host = SessionWorkerHost {
            context,
            graph_resources: resources,
            graph_wake: tokio::sync::watch::channel(0).0,
            message_traces: Arc::default(),
            run_client: Arc::new(MockRunClient::new()),
            steerable_turn: Arc::default(),
            steering_deliveries: Arc::default(),
            work_hold: crate::app::service::WorkHold::default(),
        };
        let work = host.execute(ScheduledWork::Command(ScheduledSessionCommand::immediate(
            SessionCommand::RunGraphTask(Box::new(task)),
        )));
        tokio::pin!(work);

        // Act: wait for active ownership, then stop without releasing the Env.
        let waiting = tokio::select! {
            () = &mut work => false,
            () = async {
                while host.context.current_status() != Status::InProgress
                    || background.try_read().is_ok()
                {
                    tokio::task::yield_now().await;
                }
            } => true,
        };
        assert!(waiting, "task must wait for its Env");
        cancellation.cancel();
        work.await;

        // Assert
        assert!(receiver.await.expect("completion").is_err());
        assert_eq!(host.context.current_status(), Status::Review);
        assert!(
            host.context
                .db
                .graphs()
                .load_task_turn(&execution)
                .await
                .expect("history")
                .is_none()
        );
        drop((review, ordinary_writer));
        assert!(background.try_write_owned().is_ok());
        assert!(environment.try_write_owned().is_ok());
        let task = host
            .context
            .db
            .tasks()
            .load_task("task-first")
            .await
            .expect("task")
            .expect("present");
        assert_eq!(task.attempts[0].status, TaskAttemptStatus::Canceled);
    }
}

#[tokio::test]
async fn graph_task_failures_and_cancellation_stay_out_of_chat_but_for_a_commit_outcome_while_questions_ask_there()
 {
    for scenario in [
        "factory",
        "provider",
        "cleanup",
        "pre-canceled",
        "cleanup-canceled",
        "questions",
        "effects",
        "readonly",
        "stateless",
        "isolation",
        "utility",
        "poisoned-cancel",
        "unbudgeted-effects",
    ] {
        // Arrange
        let context = graph_context(scenario).await;
        let (task, receiver) = graph_task_fixture(&context, scenario).await;
        let execution = task.request.dispatch.record.execution.clone();
        if scenario == "poisoned-cancel" {
            let token = context.cancel_token.clone();
            std::thread::spawn(move || {
                let _guard = token.lock().expect("cancel token");
                std::panic::resume_unwind(Box::new("poison cancellation lock"));
            })
            .join()
            .expect_err("poisoned lock");
        }
        let effect_prompts = Arc::new(Mutex::new(Vec::new()));
        let run_client = seeded_effect_client(&context, scenario, &effect_prompts).await;
        // Act
        let result = SessionWorkerService::process_session_command(
            &context,
            &(Arc::new(run_client) as Arc<dyn ag_worker::RunClient>),
            SessionCommand::RunGraphTask(Box::new(task)),
        )
        .await
        .expect("selected");
        let response = receiver.await.expect("worker completion");
        let history = context
            .db
            .graphs()
            .load_task_turn(&execution)
            .await
            .expect("history");
        let task = context
            .db
            .tasks()
            .load_task("task-first")
            .await
            .expect("task")
            .expect("present");

        // Assert
        let succeeds = ["questions", "readonly", "stateless"].contains(&scenario);
        assert_eq!(result.is_ok(), succeeds, "{scenario}: {result:?}");
        assert_eq!(response.is_ok(), succeeds, "{scenario}");
        assert_eq!(
            history.is_some(),
            succeeds || ["effects", "unbudgeted-effects"].contains(&scenario),
            "{scenario}"
        );
        assert_notes_stay_with_complete_turns(
            &context,
            scenario,
            succeeds,
            response.as_deref().ok(),
            &effect_prompts,
        )
        .await;
        assert_eq!(
            task.attempts[0].status,
            if succeeds {
                TaskAttemptStatus::Succeeded
            } else if ["pre-canceled", "cleanup-canceled"].contains(&scenario) {
                TaskAttemptStatus::Canceled
            } else {
                TaskAttemptStatus::Failed
            }
        );
        assert_only_questions_and_commit_outcomes_reach_chat(&context, scenario).await;
    }
}

/// Seeds an earlier note, which the node reads and its effects must not,
/// and returns the run client the effects of `scenario` submit to, which
/// records each prompt in `effect_prompts` and fails it.
async fn seeded_effect_client(
    context: &SessionWorkerContext,
    scenario: &str,
    effect_prompts: &Arc<Mutex<Vec<String>>>,
) -> MockRunClient {
    context
        .db
        .session_documents()
        .append_session_notes(
            "sess",
            &SessionDocumentAuthor::User,
            &["SEEDED_NOTE".into()],
        )
        .await
        .expect("seeded note");
    let mut run_client = MockRunClient::new();
    if ["effects", "unbudgeted-effects"].contains(&scenario) {
        let effect_prompts = Arc::clone(effect_prompts);
        run_client.expect_submit().returning(move |request| {
            effect_prompts
                .lock()
                .expect("effect prompts")
                .push(request.prompt);

            Err(ag_contracts::OneShotError::new("repair failed"))
        });
    }

    run_client
}

/// Asserts that only a complete turn published its note, not one that
/// failed, was canceled, asked questions, or whose effects failed; that
/// the output body leaves notes out; and that no effect prompt quotes the
/// document.
async fn assert_notes_stay_with_complete_turns(
    context: &SessionWorkerContext,
    scenario: &str,
    succeeds: bool,
    body: Option<&str>,
    effect_prompts: &Mutex<Vec<String>>,
) {
    let mut expected_notes = vec!["SEEDED_NOTE".to_string()];
    if succeeds && scenario != "questions" {
        expected_notes.push(node_note(scenario));
    }
    assert_eq!(session_notes(context).await, expected_notes, "{scenario}");
    if let Some(body) = body {
        assert!(!body.contains("\"notes\""), "{scenario}: {body}");
        assert!(!body.contains("graph_directives"));
    }
    let effect_prompts = effect_prompts.lock().expect("effect prompts");
    for prompt in effect_prompts.iter() {
        assert!(!prompt.contains("SEEDED_NOTE"), "{scenario}");
        assert!(!prompt.contains("Session document"), "{scenario}");
    }
    assert_eq!(
        effect_prompts.is_empty(),
        !["effects", "unbudgeted-effects"].contains(&scenario),
        "{scenario}"
    );
}

/// Asserts persisted and live chat hold the question notice for the
/// `questions` scenario, the commit outcome for the scenarios whose effects
/// fail, and nothing otherwise.
async fn assert_only_questions_and_commit_outcomes_reach_chat(
    context: &SessionWorkerContext,
    scenario: &str,
) {
    // A node whose commit fails says so once, the only line a failure adds.
    let expected_chat: &[&str] = match scenario {
        "questions" => &["task response\n\n`first` needs your input:\n1. Task question?"],
        "effects" | "unbudgeted-effects" => {
            &["\n[Commit Error] Node `first` could not be committed: repair failed\n"]
        }
        _ => &[],
    };
    let persisted: Vec<(String, String)> = context
        .db
        .sessions()
        .load_session_messages("sess")
        .await
        .expect("chat")
        .into_iter()
        .map(|message| (message.kind, message.content))
        .collect();
    let live: Vec<String> = context
        .transcript
        .lock()
        .expect("transcript")
        .messages()
        .iter()
        .map(|message| message.content.clone())
        .collect();

    assert_eq!(
        persisted,
        expected_chat
            .iter()
            .map(|text| ("workflow_notice".to_string(), (*text).to_string()))
            .collect::<Vec<_>>(),
        "{scenario}"
    );
    assert_eq!(live, expected_chat, "{scenario}");
}

#[tokio::test]
async fn redelivered_graph_questions_are_not_asked_in_chat_again() {
    // Arrange: an earlier delivery recorded this response and its question.
    let context = graph_context("questions").await;
    let (task, receiver) = graph_task_fixture(&context, "questions").await;
    let mut recorded_message = successful_turn_result("task response").assistant_message;
    recorded_message
        .questions
        .push(QuestionItem::new("Task question?"));
    let first_delivery = record_first_delivery(&context, &task, &recorded_message).await;

    // Act
    let result = SessionWorkerService::process_session_command(
        &context,
        &(Arc::new(MockRunClient::new()) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(task)),
    )
    .await
    .expect("selected");
    let response = receiver.await.expect("worker completion");

    // Assert: storage keeps the one recorded question and chat gains none.
    assert!(first_delivery);
    assert!(result.is_ok(), "{result:?}");
    assert!(response.is_ok(), "{response:?}");
    let persisted: Vec<String> = context
        .db
        .sessions()
        .load_session_messages("sess")
        .await
        .expect("chat")
        .into_iter()
        .map(|message| message.content)
        .collect();
    assert_eq!(
        persisted,
        ["task response\n\n`first` needs your input:\n1. Task question?"]
    );
    assert_eq!(
        context
            .transcript
            .lock()
            .expect("transcript")
            .messages()
            .len(),
        0
    );
    // A turn that asks questions publishes no notes.
    assert_eq!(session_notes(&context).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_redelivered_turn_repeats_no_warning_about_its_refused_note() {
    // Arrange: an earlier delivery recorded this response, whose note the
    // document refused and warned about then.
    let context = graph_context("long-note-redelivered").await;
    let (task, receiver) = graph_task_fixture(&context, "long-note-redelivered").await;
    let recorded_message = successful_turn_result("task response").assistant_message;
    let first_delivery = record_first_delivery(&context, &task, &recorded_message).await;

    // Act
    let result = SessionWorkerService::process_session_command(
        &context,
        &(Arc::new(MockRunClient::new()) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(task)),
    )
    .await
    .expect("selected");

    // Assert
    assert!(first_delivery);
    assert!(result.is_ok(), "{result:?}");
    assert!(receiver.await.expect("worker completion").is_ok());
    assert_eq!(session_notes(&context).await, Vec::<String>::new());
    assert_eq!(
        context
            .db
            .sessions()
            .load_session_messages("sess")
            .await
            .expect("chat"),
        Vec::<SessionMessageRow>::new()
    );
}

#[tokio::test]
async fn a_document_that_cannot_be_written_warns_without_failing_the_node() {
    for redelivered in [false, true] {
        // Arrange
        let (context, pool) = context_with_pool("unwritable-notes").await;
        let (task, receiver) = graph_task_fixture(&context, "unwritable-notes").await;
        if redelivered {
            let message = successful_turn_result("task response").assistant_message;
            assert!(record_first_delivery(&context, &task, &message).await);
        }
        sqlx::query(
            "CREATE TRIGGER reject_notes BEFORE INSERT ON session_document_entry BEGIN SELECT \
             RAISE(FAIL, 'NOTES_REJECTED'); END",
        )
        .execute(&pool)
        .await
        .expect("trigger");

        // Act
        let result = SessionWorkerService::process_session_command(
            &context,
            &(Arc::new(MockRunClient::new()) as Arc<dyn ag_worker::RunClient>),
            SessionCommand::RunGraphTask(Box::new(task)),
        )
        .await
        .expect("selected");

        // Assert: a redelivery repeats no warning the first delivery gave.
        assert!(result.is_ok(), "{result:?}");
        assert!(receiver.await.expect("worker completion").is_ok());
        let persisted = context
            .db
            .sessions()
            .load_session_messages("sess")
            .await
            .expect("chat");
        assert_eq!(persisted.len(), usize::from(!redelivered), "{redelivered}");
        for message in &persisted {
            assert!(message.content.contains(
                "[Session Notes Warning] Could not save the notes from node `first` of graph"
            ));
            assert!(message.content.contains("NOTES_REJECTED"));
        }
    }
}

#[tokio::test]
async fn an_unreadable_document_runs_the_node_without_it_and_warns_once_per_graph() {
    for sibling_warned in [false, true] {
        // Arrange: the document has a note, then its entries cannot be read.
        let (context, pool) = context_with_pool("unreadable-notes").await;
        let (task, receiver) = graph_task_fixture(&context, "unreadable-notes").await;
        let graph_id = task.request.dispatch.record.graph_id.clone();
        context
            .db
            .session_documents()
            .append_session_notes("sess", &SessionDocumentAuthor::User, &["Kept.".into()])
            .await
            .expect("note");
        sqlx::query("DROP TABLE session_document_entry")
            .execute(&pool)
            .await
            .expect("break the entries");
        if sibling_warned {
            // Another node of the same graph warned already.
            SessionTaskService::append_workflow_notice(
                &context.transcript,
                &context.db,
                &context.app_event_tx,
                &context.session_update_versions,
                &context.session_id,
                &format!("Graph `{graph_id}` runs its nodes without the session notes, earlier."),
            )
            .await;
        }

        // Act
        let result = SessionWorkerService::process_session_command(
            &context,
            &(Arc::new(MockRunClient::new()) as Arc<dyn ag_worker::RunClient>),
            SessionCommand::RunGraphTask(Box::new(task)),
        )
        .await
        .expect("selected");

        // Assert
        assert!(result.is_ok(), "{result:?}");
        assert!(receiver.await.expect("worker completion").is_ok());
        let persisted = context
            .db
            .sessions()
            .load_session_messages("sess")
            .await
            .expect("chat");
        assert_eq!(persisted.len(), 1, "{sibling_warned}");
        let expected = if sibling_warned {
            "earlier."
        } else {
            "[Session Notes Warning] Graph `"
        };
        assert!(
            persisted[0].content.contains(expected),
            "{}",
            persisted[0].content
        );
        assert!(persisted[0].content.contains(&format!(
            "Graph `{graph_id}` runs its nodes without the session notes"
        )));
    }
}

/// Returns the context of `scenario` over a fresh database whose pool the
/// test can change, with the `sess` session stored.
async fn context_with_pool(scenario: &'static str) -> (SessionWorkerContext, sqlx::SqlitePool) {
    let mut context = graph_context(scenario).await;
    let (db, pool) = crate::infra::db::AppRepositories::in_memory_with_pool()
        .await
        .expect("database");
    context.db = db;
    let project = context
        .db
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    context
        .db
        .sessions()
        .insert_session("sess", "gpt-6.1-sol", "main", "Review", project)
        .await
        .expect("session");

    (context, pool)
}

/// Records `message` as an earlier delivery of `task`'s turn, as the
/// scripted provider returns it with its notes left out, and returns
/// whether storage took it.
async fn record_first_delivery(
    context: &SessionWorkerContext,
    task: &GraphTaskCommand,
    message: &ag_protocol::AgentResponse,
) -> bool {
    context
        .db
        .operations()
        .mark_session_operation_running(&task.operation_id)
        .await
        .expect("running operation");

    context
        .db
        .graphs()
        .record_task_turn(
            &task.request.dispatch,
            &TaskAgentTurnMetadata {
                assistant_message: serde_json::json!(message).to_string(),
                harness_turn_report: None,
                instruction_conversation_id: Some("task-provider".into()),
                provider_conversation_id: Some("task-provider".into()),
                usage: ag_contracts::TurnUsage::default(),
            },
        )
        .await
        .expect("first delivery")
}

#[tokio::test]
async fn a_refused_graph_node_note_is_reported_in_chat_and_not_stored() {
    // Arrange
    let context = graph_context("long-note").await;
    let (task, receiver) = graph_task_fixture(&context, "long-note").await;

    // Act
    let result = SessionWorkerService::process_session_command(
        &context,
        &(Arc::new(MockRunClient::new()) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(task)),
    )
    .await
    .expect("selected");

    // Assert: the node still succeeds; only its note is refused.
    assert!(result.is_ok(), "{result:?}");
    assert!(receiver.await.expect("worker completion").is_ok());
    assert_eq!(session_notes(&context).await, Vec::<String>::new());
    let persisted = context
        .db
        .sessions()
        .load_session_messages("sess")
        .await
        .expect("chat");
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].kind, "workflow_notice");
    assert!(
        persisted[0]
            .content
            .contains("[Session Notes Warning] The session notes did not add 1 of the 1 notes"),
        "{}",
        persisted[0].content
    );
}

#[tokio::test]
async fn a_graph_node_stopped_after_its_response_is_saved_adds_no_notes() {
    // Arrange: stopping lands while the response is being saved.
    let mut context = graph_context("canceled-after-save").await;
    let (task, receiver) = graph_task_fixture(&context, "canceled-after-save").await;
    let cancellation = task.cancellation.as_ref().clone();
    let mut graphs = MockGraphRepository::new();
    graphs.expect_execution_history().returning(|_| Ok(None));
    graphs
        .expect_record_task_turn()
        .once()
        .returning(move |_, _| {
            cancellation.cancel();

            Ok(true)
        });
    context.db = context.db.with_graph_repository(Arc::new(graphs));

    // Act
    let result = SessionWorkerService::process_session_command(
        &context,
        &(Arc::new(MockRunClient::new()) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(task)),
    )
    .await
    .expect("selected");

    // Assert
    assert!(result.is_err(), "{result:?}");
    assert!(receiver.await.expect("worker completion").is_err());
    assert_eq!(session_notes(&context).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_task_worktree_writer_commits_on_its_own_branch_beside_the_session() {
    // Act & Assert
    for (has_base, decided) in [(true, false), (false, false), (true, true)] {
        assert_task_worktree_commit(has_base, decided).await;
    }
}

/// Runs a writer in its task worktree, which records a base commit when
/// `has_base`, and checks its commit there, under the identity the user
/// allowed publishing under when `decided`, and otherwise the global one;
/// without a base commit the node fails before committing.
async fn assert_task_worktree_commit(has_base: bool, decided: bool) {
    // Arrange: a chat question stays pending, as the session worker would
    // keep it while the node runs beside it.
    let mut context = graph_context("effects").await;
    *context.status.lock().expect("status") = Status::Question;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    context.app_event_tx = events_tx;
    let worktree = TaskWorktreeId::for_node(&"sess".into(), "graph", "first");
    let folder = std::path::PathBuf::from("/worktrees").join(worktree.directory_name());
    let scopes = Arc::new(Mutex::new(Vec::new()));
    let mut commands = MockSessionCommandClient::new();
    let recorded = Arc::clone(&scopes);
    commands.expect_run().returning(move |request| {
        recorded.lock().expect("scopes").push(request.scope);

        Box::pin(async {
            Ok(SessionCommandOutput {
                exit_code: Some(0),
                output: String::new(),
                sandbox: TurnNotice::SandboxAvailable,
            })
        })
    });
    context.session_commands = Arc::new(commands);
    let identity = if decided { "Decided" } else { "Global" };
    if decided {
        allow_publishing_as_decided(&context).await;
    }
    context.git_client = Arc::new(task_worktree_git(
        &worktree,
        &folder,
        (usize::from(has_base), identity),
    ));
    let mut graph = single_node_graph();
    graph.nodes[0].definition.read_only = false;
    graph.nodes[0].env_id = EnvId::TaskWorktree(worktree.clone());
    graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    graph.nodes[0].execution.post_processing = GraphPostProcessing::SessionWorkflow;
    let (mut task, receiver) = graph_task_command(&context, "effects", graph).await;
    task.request.location = GraphEnvLocation::Folder(folder);
    if has_base {
        let worktrees = context.db.task_worktrees();
        worktrees
            .fix_task_worktree_base(&worktree, "base-commit")
            .await
            .expect("base commit");
        worktrees
            .mark_task_worktree_ready(&worktree)
            .await
            .expect("ready");
    }
    // The commit message cleans to nothing, so only the node's own fallback,
    // named after the worktree's id, can be committed.
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().returning(|request| {
        let answer = if request.request_kind == ag_contracts::AgentRequestKind::UtilityPrompt {
            "\u{200b}"
        } else {
            "Add the API"
        };

        Ok(ag_contracts::OneShotSubmission {
            response: ag_protocol::AgentResponse::plain(answer),
            usage: ag_contracts::TurnUsage::default(),
        })
    });

    // Act
    let result = SessionWorkerService::process_session_command(
        &context,
        &(Arc::new(run_client) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(task)),
    )
    .await
    .expect("selected");

    // Assert
    assert_eq!(context.current_status(), Status::Question);
    let response = receiver.await.expect("worker completion");
    if !has_base {
        let error = result.expect_err("no base commit").to_string();
        assert!(error.contains("has no base commit"));
        assert!(response.is_err());
        assert!(scopes.lock().expect("scopes").is_empty());

        return;
    }
    assert!(result.is_ok());
    assert!(response.is_ok());
    // The commit hook ran in the node's own runtime sandbox.
    assert_eq!(
        *scopes.lock().expect("scopes"),
        [CommandScope::Session {
            host_caches: HostCacheSharing::Shared,
            session_id: "task-aaaaaaaa-0000-0000-0000-000000000001".into(),
        }]
    );
    // The commit notice names the node and its branch.
    let expected = format!(
        "[Commit] committed node `first` on `{}` with hash `abc1234`",
        worktree.branch()
    );
    let events = std::iter::from_fn(|| events_rx.try_recv().ok()).collect::<Vec<_>>();
    let notices = events
        .iter()
        .filter_map(|event| match event {
            AppEvent::SessionWorkflowNoticeUpdated { notice, .. } => Some(notice),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(notices.contains(&&expected), "commit notice");
    // The commit leaves the session's diff, and so its review, as it was.
    assert!(!invalidates_review(&events));
}

/// Returns whether `events` invalidate the focused review of `sess`.
fn invalidates_review(events: &[AppEvent]) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            AppEvent::SessionReviewInvalidated { session_id } if session_id.as_str() == "sess"
        )
    })
}

#[tokio::test]
async fn a_node_in_the_session_worktree_ends_its_review_unless_it_left_nothing_to_commit() {
    for has_changes in [true, false] {
        // Arrange
        let mut context = graph_context("effects").await;
        let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
        context.app_event_tx = events_tx;
        context.git_client = Arc::new(session_worktree_git(has_changes));
        let mut graph = single_node_graph();
        graph.nodes[0].definition.read_only = false;
        graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
        graph.nodes[0].execution.post_processing = GraphPostProcessing::SessionWorkflow;
        let (task, receiver) = graph_task_command(&context, "effects", graph).await;
        let mut run_client = MockRunClient::new();
        run_client.expect_submit().returning(|_| {
            Ok(ag_contracts::OneShotSubmission {
                response: ag_protocol::AgentResponse::plain("Add the API"),
                usage: ag_contracts::TurnUsage::default(),
            })
        });

        // Act
        let result = SessionWorkerService::process_session_command(
            &context,
            &(Arc::new(run_client) as Arc<dyn ag_worker::RunClient>),
            SessionCommand::RunGraphTask(Box::new(task)),
        )
        .await
        .expect("selected");

        // Assert
        assert!(result.is_ok(), "{has_changes}: {result:?}");
        assert!(receiver.await.expect("worker completion").is_ok());
        let events = std::iter::from_fn(|| events_rx.try_recv().ok()).collect::<Vec<_>>();
        assert_eq!(invalidates_review(&events), has_changes);
    }
}

/// Git of the session's worktree on `wt/sess`, whose changes one commit
/// records when `has_changes`, and which is clean otherwise.
fn session_worktree_git(has_changes: bool) -> MockGitClient {
    let mut git = MockGitClient::new();
    git.expect_detect_git_info()
        .returning(|_| Box::pin(std::future::ready(Some("wt/sess".to_string()))));
    git.expect_main_checkout_working_tree()
        .returning(|_| Box::pin(async { Ok(None) }));
    git.expect_diff_stats()
        .returning(|_, _| Box::pin(async { Ok(DiffStats::default()) }));
    git.expect_is_worktree_clean()
        .returning(move |_| Box::pin(async move { Ok(!has_changes) }));
    git.expect_diff()
        .returning(|_, _| Box::pin(async { Ok("diff --git a/api.rs b/api.rs".into()) }));
    git.expect_has_commits_since()
        .returning(|_, _| Box::pin(async { Ok(false) }));
    git.expect_head_commit_message()
        .returning(|_| Box::pin(async { Ok(None) }));
    git.expect_commit_all_preserving_single_commit()
        .times(usize::from(has_changes))
        .returning(|_, _, _, _, _| Box::pin(async { Ok(()) }));
    git.expect_head_short_hash()
        .returning(|_| Box::pin(async { Ok("abc1234".into()) }));
    git.expect_check_pre_commit_hook_ready()
        .returning(|_| Box::pin(async { Ok(()) }));

    git
}

#[tokio::test]
async fn a_node_whose_commit_hook_fails_leaves_the_chat_one_outcome_line() {
    // Act & Assert
    for in_task_worktree in [false, true] {
        assert_failed_node_commit(in_task_worktree).await;
    }
}

/// Runs a writer, in a task worktree when `in_task_worktree` and otherwise
/// in the session's worktree, whose `pre-commit` hook rejects every commit
/// attempt, and checks that the session chat and status line hold only the
/// outcome line, which names the hook and its first error line, and that
/// the node fails with the same words.
async fn assert_failed_node_commit(in_task_worktree: bool) {
    // Arrange
    let mut context = graph_context("effects").await;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    context.app_event_tx = events_tx;
    let worktree = TaskWorktreeId::for_node(&"sess".into(), "graph", "first");
    let folder = std::path::PathBuf::from("/worktrees").join(worktree.directory_name());
    let branch = if in_task_worktree {
        worktree.branch()
    } else {
        "wt/sess".to_string()
    };
    let git = git_rejecting_every_commit(branch);
    context.git_client = Arc::new(git);
    let mut graph = single_node_graph();
    graph.nodes[0].definition.read_only = false;
    graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    graph.nodes[0].execution.post_processing = GraphPostProcessing::SessionWorkflow;
    if in_task_worktree {
        graph.nodes[0].env_id = EnvId::TaskWorktree(worktree.clone());
    }
    let graph_id = graph.id.clone();
    let (mut task, receiver) = graph_task_command(&context, "effects", graph).await;
    if in_task_worktree {
        task.request.location = GraphEnvLocation::Folder(folder);
        let worktrees = context.db.task_worktrees();
        worktrees
            .fix_task_worktree_base(&worktree, "base-commit")
            .await
            .expect("base commit");
        worktrees
            .mark_task_worktree_ready(&worktree)
            .await
            .expect("ready");
    }
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().returning(|_| {
        Ok(ag_contracts::OneShotSubmission {
            response: ag_protocol::AgentResponse::plain("Fix the build"),
            usage: ag_contracts::TurnUsage::default(),
        })
    });

    // Act
    let result = SessionWorkerService::process_session_command(
        &context,
        &(Arc::new(run_client) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(task)),
    )
    .await
    .expect("selected");

    // Assert
    let outcome =
        "Node `first` could not be committed: the `pre-commit` hook failed: ruff....Failed";
    assert_eq!(
        result.expect_err("commit fails the node").to_string(),
        outcome
    );
    assert!(receiver.await.expect("worker completion").is_err());
    let expected = format!("\n[Commit Error] {outcome}\n");
    let persisted: Vec<String> = context
        .db
        .sessions()
        .load_session_messages("sess")
        .await
        .expect("chat")
        .into_iter()
        .map(|message| message.content)
        .collect();
    let live: Vec<String> = context
        .transcript
        .lock()
        .expect("transcript")
        .messages()
        .iter()
        .map(|message| message.content.clone())
        .collect();
    let events = std::iter::from_fn(|| events_rx.try_recv().ok()).collect::<Vec<_>>();
    assert_eq!(persisted, std::slice::from_ref(&expected));
    assert_eq!(live, [expected]);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AppEvent::SessionProgressUpdated { .. }))
    );
    // Changes a failed commit leaves in the session's worktree end its
    // review; a task worktree's never reach the session's diff.
    assert_eq!(invalidates_review(&events), !in_task_worktree);
    assert!(
        context
            .graph_activity
            .node_commits()
            .of_graph("sess", &graph_id)
            .is_empty()
    );
}

#[tokio::test]
async fn a_node_whose_commit_failed_commits_again_without_running_its_turn() {
    // Arrange: the first attempt runs its turn, and its commit fails.
    let mut context = graph_context("effects").await;
    let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
    context.app_event_tx = events_tx;
    let UncommittedNode {
        folder,
        graph_id,
        record,
        revision,
        saved,
        status: uncommitted,
        worktree,
    } = fail_node_commit(&mut context).await;
    context
        .db
        .graphs()
        .continue_node(&ag_session::ContinueGraphNodeRequest {
            action_id: uuid::Uuid::new_v4().to_string(),
            execution: record.execution.clone(),
            graph_id: graph_id.clone(),
            kind: ag_session::GraphNodeContinuation::RetryCommit,
            node_id: "first".into(),
            revision,
        })
        .await
        .expect("retry the commit");
    let dispatch = claimed_dispatch(
        context
            .db
            .graph_dispatch()
            .claim(
                &graph_id,
                revision,
                "first",
                &uuid::Uuid::new_v4().to_string(),
                &GraphEnvLocation::Folder(folder.clone()),
            )
            .await
            .expect("claim the retry"),
    );
    // The retry runs no turn, so its factory takes no call, and the commit
    // succeeds this time.
    let (mut retry, receiver) = command_for_dispatch(
        &context,
        "effects",
        dispatch,
        (MockSessionRunFactory::new(), CancellationToken::new()),
    )
    .await;
    retry.request.location = GraphEnvLocation::Folder(folder.clone());
    context.git_client = Arc::new(task_worktree_git(&worktree, &folder, (1, "Global")));
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().returning(|request| {
        assert_eq!(
            request.request_kind,
            ag_contracts::AgentRequestKind::UtilityPrompt
        );

        Ok(ag_contracts::OneShotSubmission {
            response: ag_protocol::AgentResponse::plain("\u{200b}"),
            usage: ag_contracts::TurnUsage::default(),
        })
    });

    // Act
    let result = SessionWorkerService::process_session_command(
        &context,
        &(Arc::new(run_client) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(retry)),
    )
    .await
    .expect("selected");

    // Assert: the saved response settles the node, and the commit is made.
    assert_eq!(uncommitted, GraphNodeStatus::Uncommitted);
    assert!(result.is_ok());
    assert_eq!(receiver.await.expect("worker completion"), Ok(saved));
    let notices = std::iter::from_fn(|| events_rx.try_recv().ok())
        .filter_map(|event| match event {
            AppEvent::SessionWorkflowNoticeUpdated { notice, .. } => Some(notice),
            _ => None,
        })
        .collect::<Vec<_>>();
    let expected = format!(
        "[Commit] committed node `first` on `{}` with hash `abc1234`",
        worktree.branch()
    );
    assert!(notices.contains(&expected));
}

/// Runs the commit-only retry of an effects node whose saved response is
/// `saved`, in a context named `scenario`, with git that expects no call.
async fn run_commit_retry_of(
    scenario: &'static str,
    saved: String,
) -> (
    Result<(), crate::app::session::SessionError>,
    oneshot::Receiver<Result<String, ag_contracts::OneShotError>>,
) {
    let mut context = graph_context(scenario).await;
    // The retry runs no turn, so the fixture's factory takes no call.
    let (task, receiver) = graph_task_fixture(&context, "wait-canceled").await;
    let mut graphs = MockGraphRepository::new();
    graphs.expect_execution_history().returning(|_| {
        Ok(Some(ag_store::GraphNodeHistory {
            attachments: Vec::new(),
            continuation_prompt: None,
            retries_commit: true,
            text: String::new(),
        }))
    });
    graphs.expect_load_task_turn().returning(move |_| {
        Ok(Some(TaskAgentTurnMetadata {
            assistant_message: saved.clone(),
            harness_turn_report: None,
            instruction_conversation_id: None,
            provider_conversation_id: None,
            usage: ag_contracts::TurnUsage::default(),
        }))
    });
    context.db = context.db.with_graph_repository(Arc::new(graphs));

    let result = SessionWorkerService::process_session_command(
        &context,
        &(Arc::new(MockRunClient::new()) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(task)),
    )
    .await
    .expect("selected");

    (result, receiver)
}

#[tokio::test]
async fn a_commit_retry_of_an_unreadable_saved_response_fails_without_committing() {
    // Arrange
    let saved = "not a response".to_string();

    // Act
    let (result, receiver) = run_commit_retry_of("effects", saved).await;

    // Assert
    assert!(result.is_err());
    assert!(receiver.await.expect("worker completion").is_err());
}

#[tokio::test]
async fn a_commit_retry_of_a_saved_response_with_questions_commits_nothing() {
    // Arrange
    let mut response = successful_turn_result("task response").assistant_message;
    response.questions.push(QuestionItem::new("Task question?"));
    let saved = serde_json::json!(response).to_string();

    // Act
    let (result, receiver) = run_commit_retry_of("effects", saved.clone()).await;

    // Assert
    assert!(result.is_ok());
    assert_eq!(receiver.await.expect("worker completion"), Ok(saved));
}

#[tokio::test]
async fn a_commit_retry_of_a_node_whose_worktree_is_gone_fails_without_committing() {
    // Arrange
    let saved =
        serde_json::json!(successful_turn_result("task response").assistant_message).to_string();

    // Act
    let (result, receiver) = run_commit_retry_of("isolation", saved).await;

    // Assert
    assert!(result.is_err());
    assert!(receiver.await.expect("worker completion").is_err());
}

/// A task-worktree node whose turn ran and was saved and whose commit the
/// repository's hook rejected, so its execution failed.
struct UncommittedNode {
    folder: std::path::PathBuf,
    graph_id: String,
    record: ag_worker::GraphExecutionRecord,
    revision: std::num::NonZeroU64,
    saved: String,
    status: GraphNodeStatus,
    worktree: TaskWorktreeId,
}

/// Runs the first attempt of the node `first` of a one-node graph in
/// `context`, whose commit fails, and fails its execution as the worker does.
async fn fail_node_commit(context: &mut SessionWorkerContext) -> UncommittedNode {
    let worktree = TaskWorktreeId::for_node(&"sess".into(), "graph", "first");
    let folder = std::path::PathBuf::from("/worktrees").join(worktree.directory_name());
    context.git_client = Arc::new(git_rejecting_every_commit(worktree.branch()));
    let mut commands = MockSessionCommandClient::new();
    commands.expect_run().returning(|_| {
        Box::pin(async {
            Ok(SessionCommandOutput {
                exit_code: Some(0),
                output: String::new(),
                sandbox: TurnNotice::SandboxAvailable,
            })
        })
    });
    context.session_commands = Arc::new(commands);
    let mut graph = single_node_graph();
    graph.nodes[0].definition.read_only = false;
    graph.nodes[0].env_id = EnvId::TaskWorktree(worktree.clone());
    graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
    graph.nodes[0].execution.post_processing = GraphPostProcessing::SessionWorkflow;
    let graph_id = graph.id.clone();
    let revision = graph.revision;
    let (mut task, _receiver) = graph_task_command(context, "effects", graph).await;
    task.request.location = GraphEnvLocation::Folder(folder.clone());
    let record = task.request.dispatch.record.clone();
    let worktrees = context.db.task_worktrees();
    worktrees
        .fix_task_worktree_base(&worktree, "base-commit")
        .await
        .expect("base commit");
    worktrees
        .mark_task_worktree_ready(&worktree)
        .await
        .expect("ready");
    let mut run_client = MockRunClient::new();
    run_client.expect_submit().returning(|_| {
        Ok(ag_contracts::OneShotSubmission {
            response: ag_protocol::AgentResponse::plain("Fix the build"),
            usage: ag_contracts::TurnUsage::default(),
        })
    });
    let failure = SessionWorkerService::process_session_command(
        context,
        &(Arc::new(run_client) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(task)),
    )
    .await
    .expect("selected")
    .expect_err("the commit fails the node")
    .to_string();
    context
        .db
        .graph_dispatch()
        .fail(&record, &failure)
        .await
        .expect("fail the node");
    let saved = context
        .db
        .graphs()
        .load_task_turn(&record.execution)
        .await
        .expect("saved turn")
        .expect("the turn was saved before its effects")
        .assistant_message;
    let status = context
        .db
        .graphs()
        .progress(&graph_id)
        .await
        .expect("progress")
        .expect("graph")
        .nodes[0]
        .status;

    UncommittedNode {
        folder,
        graph_id,
        record,
        revision,
        saved,
        status,
        worktree,
    }
}

/// Git of a worktree on `branch` with changes to commit, whose `pre-commit`
/// hook rejects every commit attempt.
fn git_rejecting_every_commit(branch: String) -> MockGitClient {
    let mut git = MockGitClient::new();
    git.expect_detect_git_info()
        .returning(move |_| Box::pin(std::future::ready(Some(branch.clone()))));
    git.expect_main_checkout_working_tree()
        .returning(|_| Box::pin(async { Ok(None) }));
    git.expect_diff_stats()
        .returning(|_, _| Box::pin(async { Ok(DiffStats::default()) }));
    git.expect_is_worktree_clean()
        .returning(|_| Box::pin(async { Ok(false) }));
    git.expect_diff()
        .returning(|_, _| Box::pin(async { Ok("diff --git a/api.rs b/api.rs".into()) }));
    git.expect_has_commits_since()
        .returning(|_, _| Box::pin(async { Ok(false) }));
    git.expect_global_commit_identity().returning(|| {
        Box::pin(async {
            Ok(Some(ag_git::CommitIdentity {
                name: "Global".into(),
                email: "global@example.com".into(),
            }))
        })
    });
    let rejected = || GitError::CommandFailed {
        command: ag_git::PRE_COMMIT_HOOK_LABEL.into(),
        stderr: "ruff....Failed\n- hook id: ruff\nE501 line too long".into(),
    };
    git.expect_commit_node_changes()
        .returning(move |_, _, _, _, _| Box::pin(async move { Err(rejected()) }));
    git.expect_commit_all_preserving_single_commit()
        .returning(move |_, _, _, _, _| Box::pin(async move { Err(rejected()) }));
    git.expect_head_commit_message()
        .returning(|_| Box::pin(async { Ok(None) }));

    git
}

/// Records that the user allowed publishing the session's nodes under the
/// identity named `Decided`.
async fn allow_publishing_as_decided(context: &SessionWorkerContext) {
    context
        .db
        .node_pull_requests()
        .record_session_node_publish(&ag_session::SessionNodePublish {
            session_id: "sess".into(),
            remote_name: "origin".into(),
            repository_url: "https://github.com/owner/repo".into(),
            is_enabled: true,
            identity: Some(ag_session::CommitIdentity {
                name: "Decided".into(),
                email: "decided@example.com".into(),
            }),
            decided_at: 1,
        })
        .await
        .expect("decision");
}

/// Git of task worktree `worktree` at `folder`: on its own branch, with
/// changes that `commits` evolving commits against `base-commit` record
/// after running the commit hooks, written by the person named `identity`;
/// the user's global configuration names `Global`; nothing is pushed.
fn task_worktree_git(
    worktree: &TaskWorktreeId,
    folder: &std::path::Path,
    (commits, identity): (usize, &'static str),
) -> MockGitClient {
    let mut git = MockGitClient::new();
    let branch = worktree.branch();
    git.expect_detect_git_info()
        .returning(move |_| Box::pin(std::future::ready(Some(branch.clone()))));
    git.expect_main_checkout_working_tree()
        .returning(|_| Box::pin(async { Ok(None) }));
    let in_worktree = folder.to_path_buf();
    git.expect_is_worktree_clean()
        .withf(move |path| *path == in_worktree)
        .returning(|_| Box::pin(async { Ok(false) }));
    git.expect_diff()
        .withf(|_, base| base == "base-commit")
        .returning(|_, _| Box::pin(async { Ok("diff --git a/api.rs b/api.rs".into()) }));
    git.expect_has_commits_since()
        .withf(|_, base| base == "base-commit")
        .returning(|_, _| Box::pin(async { Ok(false) }));
    let in_worktree = folder.to_path_buf();
    let fallback = format!(
        "Update node {}",
        worktree.worktree_id.chars().take(8).collect::<String>()
    );
    git.expect_global_commit_identity().returning(|| {
        Box::pin(async {
            Ok(Some(ag_git::CommitIdentity {
                name: "Global".into(),
                email: "global@example.com".into(),
            }))
        })
    });
    git.expect_commit_node_changes()
        .withf(move |path, base, message, by, _| {
            *path == in_worktree
                && base == "base-commit"
                && message.starts_with(&fallback)
                && by.name == identity
        })
        .times(commits)
        .returning(|path, _, _, _, hooks| {
            Box::pin(async move { hooks.run_pre_commit(path).await.map(|_| ()) })
        });
    git.expect_head_short_hash()
        .returning(|_| Box::pin(async { Ok("abc1234".into()) }));
    git.expect_check_pre_commit_hook_ready()
        .returning(|_| Box::pin(async { Ok(()) }));

    git
}

#[tokio::test]
async fn graph_readers_run_without_hiding_a_pending_chat_question() {
    // Arrange: the node's graph lease, not the reader, owns session status.
    let context = graph_context("reader").await;
    *context.status.lock().expect("status") = Status::Question;
    let (task, receiver) = graph_task_fixture(&context, "reader").await;

    // Act
    let result = SessionWorkerService::process_session_command(
        &context,
        &(Arc::new(MockRunClient::new()) as Arc<dyn ag_worker::RunClient>),
        SessionCommand::RunGraphTask(Box::new(task)),
    )
    .await
    .expect("selected");

    // Assert
    assert!(result.is_ok(), "{result:?}");
    assert!(receiver.await.expect("worker completion").is_ok());
    assert_eq!(context.current_status(), Status::Question);
}

#[tokio::test]
async fn graph_nodes_settle_blank_answers_without_effects_or_success_events() {
    for scenario in [
        "empty-answer",
        "whitespace-answer",
        "question-only",
        "blank-question",
    ] {
        // Arrange
        let mut context = graph_context(scenario).await;
        let (events_tx, mut events_rx) = tokio::sync::mpsc::unbounded_channel();
        context.app_event_tx = events_tx;
        let graph = single_node_graph();
        let (task, receiver) = graph_task_command(&context, scenario, graph).await;
        let execution = task.request.dispatch.record.execution.clone();

        // Act
        let result = SessionWorkerService::process_session_command(
            &context,
            &(Arc::new(MockRunClient::new()) as Arc<dyn ag_worker::RunClient>),
            SessionCommand::RunGraphTask(Box::new(task)),
        )
        .await
        .expect("selected");
        let response = receiver.await.expect("worker completion");
        let task = context
            .db
            .tasks()
            .load_task("task-first")
            .await
            .expect("task")
            .expect("present");

        // Assert
        assert!(result.is_ok(), "{scenario}: {result:?}");
        assert!(response.is_ok());
        assert_eq!(task.attempts[0].status, TaskAttemptStatus::Succeeded);
        assert!(
            context
                .db
                .graphs()
                .load_task_turn(&execution)
                .await
                .expect("history")
                .is_some(),
            "observed response remains available for retries"
        );
        while let Ok(event) = events_rx.try_recv() {
            assert!(!matches!(
                event,
                AppEvent::ImplementerAttemptSucceeded { .. }
            ));
        }
        if scenario == "blank-question" {
            assert_eq!(
                context.transcript.lock().expect("transcript").messages(),
                &[] as &[SessionMessage]
            );
            assert_eq!(
                context
                    .db
                    .sessions()
                    .load_session_messages("sess")
                    .await
                    .expect("chat"),
                Vec::<SessionMessageRow>::new()
            );
        }
    }
}

/// Builds a graph holding only its first task-conversation node.
fn single_node_graph() -> ExecutionGraph {
    let mut graph = graph();
    graph.nodes.truncate(1);

    graph
}

async fn graph_context(scenario: &'static str) -> SessionWorkerContext {
    let mut context = queue_helper_context(Arc::new(Mutex::new(VecDeque::new()))).await;
    // Only the session's chat turns follow this; graph nodes never delegate.
    context.delegation = ag_contracts::Delegation::On { model: None };
    let project = context
        .db
        .projects()
        .upsert_project("project", None)
        .await
        .expect("project");
    context
        .db
        .sessions()
        .insert_session("sess", "gpt-6.1-sol", "main", "Review", project)
        .await
        .expect("session");
    context.folder = "workspace".into();
    context.fs_client = Arc::new(mock_fs_client_with_existing_directories());
    let mut git = MockGitClient::new();
    git.expect_detect_git_info().returning(move |_| {
        Box::pin(async move {
            Some(
                if scenario == "isolation" {
                    "main"
                } else {
                    "wt/sess"
                }
                .into(),
            )
        })
    });
    git.expect_main_checkout_working_tree()
        .returning(|_| Box::pin(async { Ok(None) }));
    git.expect_diff_stats()
        .returning(|_, _| Box::pin(async { Ok(DiffStats::default()) }));
    if [
        "empty-answer",
        "whitespace-answer",
        "question-only",
        "blank-question",
    ]
    .contains(&scenario)
    {
        git.expect_is_worktree_clean().times(0);
    } else {
        git.expect_is_worktree_clean().returning(|_| {
            Box::pin(async {
                Err(GitError::CommandFailed {
                    command: "status".into(),
                    stderr: "index locked".into(),
                })
            })
        });
    }
    context.git_client = Arc::new(git);
    *context.status.lock().expect("status") = Status::Review;

    context
}

async fn graph_task_fixture(
    context: &SessionWorkerContext,
    scenario: &'static str,
) -> (
    GraphTaskCommand,
    oneshot::Receiver<Result<String, ag_contracts::OneShotError>>,
) {
    let mut graph = single_node_graph();
    if ["effects", "readonly", "unbudgeted-effects", "wait-canceled"].contains(&scenario) {
        graph.nodes[0].definition.read_only = false;
        graph.nodes[0].execution.workspace_access = GraphWorkspaceAccess::ExclusiveWrite;
        graph.nodes[0].execution.post_processing = GraphPostProcessing::SessionWorkflow;
    }
    if scenario == "stateless" {
        graph.nodes[0].agent = ag_session::AgentSelection::new(
            ag_session::AgentKind::Claude,
            ag_session::AgentModel::ClaudeSonnet55,
        );
    }

    graph_task_command(context, scenario, graph).await
}

async fn graph_task_command(
    context: &SessionWorkerContext,
    scenario: &'static str,
    graph: ExecutionGraph,
) -> (
    GraphTaskCommand,
    oneshot::Receiver<Result<String, ag_contracts::OneShotError>>,
) {
    context
        .db
        .graphs()
        .save_graph(&graph, None)
        .await
        .expect("save graph");
    let dispatch = claimed_dispatch(
        context
            .db
            .graph_dispatch()
            .claim(
                &graph.id,
                graph.revision,
                &graph.nodes[0].id,
                "aaaaaaaa-0000-0000-0000-000000000001",
                &GraphEnvLocation::Folder(context.folder.clone()),
            )
            .await
            .expect("claim"),
    );
    let cancellation = CancellationToken::new();
    let factory = graph_factory(scenario, &cancellation);

    command_for_dispatch(context, scenario, dispatch, (factory, cancellation)).await
}

/// Builds the command that runs the claimed `dispatch`, whose turn would run
/// through `factory` unless `cancellation` stops it.
async fn command_for_dispatch(
    context: &SessionWorkerContext,
    scenario: &'static str,
    dispatch: ag_worker::GraphDispatch,
    (factory, cancellation): (MockSessionRunFactory, CancellationToken),
) -> (
    GraphTaskCommand,
    oneshot::Receiver<Result<String, ag_contracts::OneShotError>>,
) {
    let operation_id = task_operation_id(&dispatch.record.execution).to_string();
    // The session's project shares host caches, which graph turns carry.
    if let Some(project_id) = context
        .db
        .sessions()
        .load_session_project_id(&context.session_id)
        .await
        .expect("project lookup")
    {
        context
            .db
            .settings()
            .upsert_project_setting(
                project_id,
                crate::domain::setting::SettingName::ShareHostCaches,
                "true",
            )
            .await
            .expect("host-cache sharing");
    }
    if scenario == "pre-canceled" {
        cancellation.cancel();
    }
    let (sender, receiver) = oneshot::channel();
    let mut task = GraphTaskCommand {
        cancellation: Arc::new(cancellation),
        completion: GraphTaskCompletion::new(sender),
        factory: Arc::new(factory),
        operation_id,
        request: GraphRunRequest {
            build_jobs: None,
            dispatch,
            location: GraphEnvLocation::Folder(context.folder.clone()),
            permission_mode: if scenario == "readonly" {
                PermissionMode::ReadOnly
            } else {
                PermissionMode::AutoEdit
            },
            provider_call_budget: (scenario != "unbudgeted-effects")
                .then(|| ProviderCallBudget::new(2)),
        },
        resources: test_graph_resources(),
        tool_environment: ag_contracts::ToolEnvironment::with_build_jobs(
            std::num::NonZeroUsize::MIN,
            |_| None,
        ),
    };
    if scenario == "utility" {
        task.request.dispatch.record.execution = ag_session::GraphExecutionRef::UtilityRun {
            run_id: "utility".into(),
        };
    }

    (task, receiver)
}

fn graph_factory(
    scenario: &'static str,
    cancellation: &CancellationToken,
) -> MockSessionRunFactory {
    let mut factory = MockSessionRunFactory::new();
    if scenario == "factory" {
        factory
            .expect_create_graph_task()
            .once()
            .returning(|_, _, _| Err(AgentError::Runtime("factory failed".into())));
    } else if ![
        "pre-canceled",
        "isolation",
        "utility",
        "poisoned-cancel",
        "wait-canceled",
    ]
    .contains(&scenario)
    {
        let mut channel = MockAgentChannel::new();
        channel
            .expect_run_turn()
            .once()
            .returning(move |_, request, _| {
                assert_eq!(request.continuation.provider_conversation_id(), None);
                assert_eq!(request.continuation.replay_transcript(), None);
                assert_eq!(request.host_caches, HostCacheSharing::Shared);
                assert_eq!(request.delegation, ag_contracts::Delegation::Off);
                // A document that cannot be read leaves the section out.
                assert_eq!(
                    request.prompt.text.contains("Session document (version"),
                    scenario != "unreadable-notes"
                );
                assert_eq!(request.tool_environment.get("CARGO_BUILD_JOBS"), Some("1"));
                Box::pin(async move {
                    if scenario == "provider" {
                        return Err(AgentError::Backend("provider failed".into()));
                    }
                    let answer = match scenario {
                        "empty-answer" | "question-only" | "blank-question" => "",
                        "whitespace-answer" => " \t\n",
                        _ => "task response",
                    };
                    let mut result = successful_turn_result(answer);
                    if scenario != "unreadable-notes" {
                        result.assistant_message.notes = vec![node_note(scenario)];
                    }
                    // Nodes never orchestrate, so a directive never reaches
                    // their saved response.
                    result.assistant_message.graph_directives =
                        vec![ag_protocol::GraphDirectiveItem::from_value(
                            serde_json::json!("resume"),
                        )];
                    if ["questions", "question-only", "blank-question"].contains(&scenario) {
                        result.assistant_message.questions.push(QuestionItem::new(
                            if scenario == "blank-question" {
                                " \t\n"
                            } else {
                                "Task question?"
                            },
                        ));
                    }
                    result.provider_conversation_id = Some("task-provider".into());
                    Ok(result)
                })
            });
        let cancel = cancellation.clone();
        channel
            .expect_shutdown_session()
            .once()
            .returning(move |_| {
                if scenario == "cleanup-canceled" {
                    cancel.cancel();
                }
                Box::pin(async move {
                    if scenario == "cleanup" {
                        Err(AgentError::Runtime("cleanup failed".into()))
                    } else {
                        Ok(())
                    }
                })
            });
        let client = SessionRunClient::from_channel("isolated-task".into(), Arc::new(channel));
        factory
            .expect_create_graph_task()
            .once()
            .returning(move |_, _, _| Ok(client.clone()));
    }

    factory
}

/// Returns the note the scripted provider's response carries in
/// `scenario`: one longer than the session document takes for the
/// `long-note` scenarios, a short finding otherwise.
fn node_note(scenario: &str) -> String {
    if scenario.starts_with("long-note") {
        return "n".repeat(SESSION_DOCUMENT_NOTE_MAX_BYTES + 1);
    }

    format!("{scenario} finding")
}

/// Returns the notes of the session document of `sess`, in version order.
async fn session_notes(context: &SessionWorkerContext) -> Vec<String> {
    context
        .db
        .session_documents()
        .load_session_document("sess")
        .await
        .expect("session document")
        .entries
        .into_iter()
        .map(|entry| entry.text)
        .collect()
}

#[tokio::test]
async fn abandoned_graph_commands_notify_their_waiting_executor() {
    // Arrange
    let (sender, missing_body) = oneshot::channel();
    let completion = GraphTaskCompletion::new(sender);
    completion.finish(Ok(()));
    assert!(missing_body.await.expect("reply").is_err());
    let (sender, receiver) = oneshot::channel();
    let completion = GraphTaskCompletion::new(sender);
    let cancellation = Arc::new(CancellationToken::new());
    let command = ScheduledSessionCommand::immediate(SessionCommand::RunGraphTask(Box::new(
        GraphTaskCommand {
            cancellation: cancellation.clone(),
            completion: completion.clone(),
            factory: Arc::new(MockSessionRunFactory::new()),
            operation_id: "operation".into(),
            request: run_request(),
            resources: test_graph_resources(),
            tool_environment: ag_contracts::ToolEnvironment::default(),
        },
    )));
    let context = queue_helper_context(Arc::new(Mutex::new(VecDeque::new()))).await;

    // Act
    assert!(!command.can_run_while_question());
    cancellation.cancel();
    assert!(command.can_run_while_question());
    SessionWorkerService::complete_skipped_session_command(&context, &command.command).await;
    completion.finish(Err("duplicate completion".into()));

    // Assert
    assert!(
        receiver
            .await
            .expect("completion")
            .expect_err("closed")
            .to_string()
            .contains("canceled or already settled")
    );
}
