+++
title = "Graph Node API"
description = "Reference for what an execution graph node receives and returns, the functions that drive graphs, and the remote-control graph messages."
weight = 8
+++

This page is the field-level reference for a graph node's inputs and outputs and for the
functions a caller uses to drive graphs. The
[Graph Executor](@/docs/core-components/execution-components/graph-executor.md) explains
dispatch, and
[Graph Chat API](@/docs/core-components/execution-components/graph-chat-api.md) covers
the chat's side.

## Node Inputs

A task-conversation node's prompt is built from these parts, in order:

| Part                   | Form                                                                                                                        |
| ---------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| Agent definition       | The definition's prompt, as the turn's agent profile                                                                        |
| Request                | The graph's request: the user's message, or for directive nodes a host sentence when the turn has no unchanged user message |
| Objective and handoffs | "Graph objective and exact bound results (JSON data):" then `{"objective", "bound_results"}`                                |
| Session document       | The document section, when it can be read                                                                                   |
| Continuation           | "Current instruction for this attempt:" for a retry, answers, or a reply                                                    |
| Images                 | The request's and replies' attachments, last                                                                                |

Each `bound_results` entry is `{reference, body}`. `body` is the producer's complete
saved response. `reference` is the `GraphResolvedInput` `{name, result}`, whose `result`
is the `GraphResultRef`
`{execution, graph_id, graph_revision, id, node_id, output_name, schema, version}`;
`execution` is `{"TaskAttempt": {attempt_id, operation_id, task_id}}` or
`{"UtilityRun": {run_id}}`. A redelivered node keeps the inputs pinned at its claim.

The session document section lists the entries since the newest replacement, oldest
first, as one fenced JSON array within 16 KiB. Each entry is
`{version, author, kind, text}`: `author` is
`{"kind": "graph_node", execution_id, graph_id, node_id}`, `{"kind": "user"}`, or
`{"kind": "main_chat"}`, and `kind` is `note` or `replace`. Only `text` is the author's,
escaped.

```json
{"version":1,"author":{"kind":"graph_node","execution_id":"attempt-1","graph_id":"graph","node_id":"plan"},"kind":"note","text":"Done."}
```

The turn runs with these host settings:

| Setting            | Value                                                                       |
| ------------------ | --------------------------------------------------------------------------- |
| Working directory  | The session worktree, or the node's task worktree, shared with its children |
| Permissions        | The host ceiling intersected with the definition's                          |
| Provider calls     | The graph's shared budget, first call reserved before the claim             |
| Tool environment   | Build job caps for a writer; none for a reader                              |
| Sandbox escapes    | `SandboxEscapes::Unavailable`                                               |
| Orchestrator brief | None, so the node's directives are never honoured                           |
| Context compaction | Off                                                                         |

A writer with `SessionWorkflow` post-processing commits its changes after the turn;
nothing else a node does reaches the session's branch. A node cannot add nodes,
children, or graphs: only an approved `/graph` proposal or an orchestrator directive
can.

A fresh utility node gets one prompt of its definition's prompt, "Objective:", the
request, and one "Bound input <name> (untrusted result data):" block per input, runs at
`ReasoningLevel::High`, and answers under its response profile: `UtilityPrompt`
(`{"answer"}`), `FocusedReview`, or `ReviewMetadata`. It reads no session document.

## Node Outputs

A task-conversation node answers with the session turn's `AgentResponse`:

| Field                     | Type                       | Bounds                                          | What the host does                                                          |
| ------------------------- | -------------------------- | ----------------------------------------------- | --------------------------------------------------------------------------- |
| `answer`                  | string                     | None                                            | Kept in the saved body                                                      |
| `questions`               | array of `{text, options}` | First 5 read                                    | The node waits for answers; effects and notes are skipped                   |
| `notes`                   | array of string            | 5 per response, each 2 KiB; the document 32 KiB | Appended to the session document after effects; removed from the saved body |
| `graph_directives`        | array                      | None                                            | Dropped                                                                     |
| `review_comment_outcomes` | array                      | None                                            | Kept in the saved body; no forge effect                                     |

The saved body, the response without `notes` and `graph_directives`, is the node's
output: one immutable result version per declared output, such as `result` for a
directive node. A question-free success is validated by the host; acceptance, gates, and
evidence are host records a node cannot write.

```json
{"answer":"Mapped it.","notes":["Parser lives in src/parse.rs."]}
```

## Functions

`SessionService` in `ag-session` is the caller's entry point. Every method is `async`
and returns `Result<_, SessionError>`; a host that does not serve an operation returns
`SessionError::Operation`.

| Method                                                                                                                           | Input                                                                                       | Output                           |
| -------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------- | -------------------------------- |
| `generate_graph_proposal`                                                                                                        | `GenerateGraphProposalRequest {id, request, session_id}`                                    | `()` once generation is reserved |
| `get_graph_proposal`                                                                                                             | proposal `id`                                                                               | `Option<GraphProposalState>`     |
| `answer_graph_proposal`, `regenerate_graph_proposal`, `revise_graph_proposal`, `approve_graph_proposal`, `cancel_graph_proposal` | `id`, exact `version`, and answers or feedback                                              | `()`                             |
| `start_execution_graph`                                                                                                          | `StartExecutionGraphRequest {graph, provider_call_limits}`                                  | `()`                             |
| `get_execution_graph`                                                                                                            | `graph_id`                                                                                  | `Option<ExecutionGraphProgress>` |
| `session_graphs`                                                                                                                 | `SessionGraphsRequest {graph_id, node_id, session_id}`                                      | `SessionGraphs`                  |
| `act_on_session_graph`                                                                                                           | `SessionGraphActionRequest {action, graph_id, session_id, snapshot}`                        | `()`                             |
| `cancel_execution_graph`                                                                                                         | `GraphControlRequest {graph_id, revision}`                                                  | `()`                             |
| `resume_execution_graph`                                                                                                         | `ResumeExecutionGraphRequest {graph}`                                                       | `()`                             |
| `extend_execution_graph_budget`                                                                                                  | `ExtendGraphBudgetRequest {action_id, additional_calls, budget_id, graph}`, 1 to 1000 calls | `()`                             |
| `withdraw_execution_graph_node`                                                                                                  | `WithdrawGraphNodeRequest {action_id, actor, graph, node_id}`                               | `()`                             |
| `cancel_execution_graph_node`                                                                                                    | `CancelGraphNodeRequest {execution, graph, node_id}`                                        | `()`                             |
| `continue_execution_graph_node`                                                                                                  | `ContinueGraphNodeRequest {action_id, execution, graph_id, kind, node_id, revision}`        | `()`                             |
| `accept_execution_graph_result`                                                                                                  | `GraphResultRef`                                                                            | `()`                             |
| `get_session_document`                                                                                                           | `SessionId`                                                                                 | `SessionDocument`                |

`ContinueGraphNodeRequest::kind` is a `GraphNodeContinuation`: `Retry`,
`Answer {answers}`, `Reply {attachments, message}`, or `OrchestratorReply {message}`.
`SessionGraphAction` is `Accept {node_id, output_id}`, `Cancel`,
`ExtendBudget {additional_calls, budget_id}`, `Reply {message, node_id}`, `Resume`, or
`Retry {node_id}`.

Below the service, `ag-store` exposes the records through traits that return
`Result<_, DbError>`:

- `GraphRepository`: `save_graph`, `launch_graph`, `expand_graph`
  (`ExpandExecutionGraphRequest {graph, id, nodes}`), `load_graph`, `list_graphs`,
  `progress`, `cancel`, `withdraw_node`, `cancel_node`, `continue_node`,
  `extend_budget`, `budget_remaining`, and `accept_result`.
- `GraphProposalRepository`: `create`, `get`, `latest`, `approve`, `publish`, and
  `cancel`.
- `SessionDocumentRepository`: `load_session_document`, `load_session_document_tail`,
  `append_session_notes`, and `replace_session_document`.

`ag-session` holds the pure checks they rely on: `ExecutionGraph::validate`, `expand`,
`bind_input`, `withdrawal_closure`, `task_worktree_base`, `clean_label`, and
`display_name`, and `directive_proposal` for orchestrator nodes.

## Remote Control Messages

Remote control serves these graph messages to paired devices; the schema is
`crates/ag-remote/schema/remote_protocol.json`.

| `method`                  | Fields                                                                                                                      | Capability       |
| ------------------------- | --------------------------------------------------------------------------------------------------------------------------- | ---------------- |
| `get_session_graphs`      | `session_id`; optional `graph_id`, `node_id`, `known`                                                                       | `graphs`         |
| `act_on_session_graph`    | `action`, `graph_id`, `session_id`, `snapshot`; optional `additional_calls`, `budget_id`, `message`, `node_id`, `output_id` | `graph_actions`  |
| `generate_graph_proposal` | `message`, `session_id`                                                                                                     | `graph_proposal` |
| `answer_questions`        | `answers`, `session_id`; optional `graph_question_target`                                                                   | None named       |

`action` is `accept`, `cancel`, `extend_budget`, `reply`, `resume`, or `retry`. The
`graphs` response carries `graph`, `graphs`, `proposal`, `version`, and `unchanged`.
