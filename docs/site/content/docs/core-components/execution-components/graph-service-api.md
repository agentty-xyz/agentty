+++
title = "Graph Service API"
description = "Reference for the SessionService methods, store traits, and remote-control messages that create, drive, and read execution graphs."
weight = 10
+++

This page lists the public surface a caller uses to drive graphs: the `SessionService`
methods of `ag-session`, the `ag-store` traits under them, and the remote-control
messages.
[Graph Chat API](@/docs/core-components/execution-components/graph-chat-api.md) and
[Graph Node API](@/docs/core-components/execution-components/graph-node-api.md) cover
the model-facing interfaces.

## SessionService

Every method is `async` and returns `Result<_, SessionError>`. A host serves the graph
reads and actions only when `SessionBackend::supports` reports the matching
`SessionOperation`: `Graphs` for `session_graphs`, `GraphActions` for
`act_on_session_graph`, `GenerateGraphProposal` for `generate_graph_proposal`,
`SessionDocument` for `get_session_document`, and `MessageImages` for
`send_message_with_images`; others return `SessionError::Operation`.

| Method                          | Input                                                                                | Output                           | Errors                                                                                                                                                   |
| ------------------------------- | ------------------------------------------------------------------------------------ | -------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `generate_graph_proposal`       | `GenerateGraphProposalRequest {id, request, session_id}`                             | `()` once generation is reserved | Admission, permissions, or persistence                                                                                                                   |
| `get_graph_proposal`            | `id`                                                                                 | `Option<GraphProposalState>`     | Query delivery or persistence                                                                                                                            |
| `answer_graph_proposal`         | `id`, `version: u32`, `answers: Vec<String>`                                         | `()`                             | Stale version, incomplete answers, or generation limit                                                                                                   |
| `regenerate_graph_proposal`     | `id`, `version: u32`                                                                 | `()`                             | Stale version, approved proposal, or exhausted limit                                                                                                     |
| `revise_graph_proposal`         | `id`, `version: u32`, `feedback: TurnPrompt`                                         | `()`                             | Stale version, empty feedback, approved proposal, or exhausted limit                                                                                     |
| `approve_graph_proposal`        | `id`, `version: u32`                                                                 | `()`                             | Stale version, resolution, permissions, or publication                                                                                                   |
| `cancel_graph_proposal`         | `id`, `version: u32`                                                                 | `()`                             | Stale version or already approved                                                                                                                        |
| `start_execution_graph`         | `StartExecutionGraphRequest {graph, provider_call_limits}`                           | `()`                             | Unsupported profiles, stale or conflicting identities, missing budgets, ineligible sessions, persistence or delivery                                     |
| `get_execution_graph`           | `graph_id`                                                                           | `Option<ExecutionGraphProgress>` | Persistence or query delivery                                                                                                                            |
| `session_graphs`                | `SessionGraphsRequest {graph_id, node_id, session_id}`                               | `SessionGraphs`                  | A graph of another session; persistence or query delivery                                                                                                |
| `act_on_session_graph`          | `SessionGraphActionRequest {action, graph_id, session_id, snapshot}`                 | `()`                             | A graph of another session, a changed snapshot, an action it does not offer, an empty reply, calls outside 1 to 1000, admission or delivery              |
| `cancel_execution_graph`        | `GraphControlRequest {graph_id, revision}`                                           | `()`                             | Missing or stale graph; failed cancellation                                                                                                              |
| `resume_execution_graph`        | `ResumeExecutionGraphRequest {graph}`                                                | `()`                             | Canceled or stale graph, no recorded launch limits, ineligible session                                                                                   |
| `extend_execution_graph_budget` | `ExtendGraphBudgetRequest {action_id, additional_calls, budget_id, graph}`           | `()`                             | Stale, completed, or canceled graph, unknown budget, calls outside 1 to 1000, reused action identity, persistence                                        |
| `withdraw_execution_graph_node` | `WithdrawGraphNodeRequest {action_id, actor, graph, node_id}`                        | `()`                             | Stale, canceled, completed, or focused-review graph, unknown or withdrawn node, a started node, child, or dependent, reused action identity, persistence |
| `cancel_execution_graph_node`   | `CancelGraphNodeRequest {execution, graph, node_id}`                                 | `()`                             | Stale, canceled, or focused-review graph, an execution that is not the latest or no longer runs, a node outside a task conversation, persistence         |
| `continue_execution_graph_node` | `ContinueGraphNodeRequest {action_id, execution, graph_id, kind, node_id, revision}` | `()`                             | Stale source, partial answers, reused action identity, canceled graph, persistence or delivery                                                           |
| `accept_execution_graph_result` | `GraphResultRef`                                                                     | `()`                             | Stale or unvalidated reference; persistence                                                                                                              |
| `get_session_document`          | `&SessionId`                                                                         | `SessionDocument`                | Not served or unreadable; `SessionError::NotFound` outside the caller's scope                                                                            |
| `get_session`                   | `&SessionId`                                                                         | `Option<Session>`                | Unreadable data                                                                                                                                          |
| `send_message`                  | `&SessionId`, message                                                                | `()`                             | The session cannot accept or enqueue it                                                                                                                  |
| `send_message_with_images`      | `&SessionId`, message, `Vec<MessageImage>`                                           | `()`                             | The session cannot accept or enqueue it                                                                                                                  |
| `answer_questions`              | `&SessionId`, `AnswerQuestionsRequest {answers, attachments, graph_question_target}` | `()`                             | Stale or incomplete answers, or not enqueued                                                                                                             |

`send_message` and `send_message_with_images` are how an API caller replies to waiting
graph work: a message answers a waiting item first, in the order of
[reply order](@/docs/core-components/execution-components/graph-proposals.md#reply-order).
`get_session` returns the session's graph summary and `graph_question_target`, which
`answer_questions` echoes to answer a node's questions.

`GraphNodeContinuation` is `Retry`, `RetryCommit`, `Answer {answers}`,
`Reply {attachments, message}`, or `OrchestratorReply {message}`; the host's own routes
send `Reply`, and `Answer` is the structured form a service caller may send.
`RetryCommit` runs only the commit steps of an `Uncommitted` node on its saved turn, and
the store refuses it for any other node; `Retry {node_id}` sends it for such a node.
`SessionGraphAction` is `Accept {node_id, output_id}`, `Cancel`,
`ExtendBudget {additional_calls, budget_id}`, `Reply {message, node_id}`, `Resume`, or
`Retry {node_id}`.

## Store Traits

Each trait's doc comments are its reference; the methods return `Result<_, DbError>`.

| Trait                            | For                                                                             | Source in `crates/ag-store/src/` |
| -------------------------------- | ------------------------------------------------------------------------------- | -------------------------------- |
| `GraphRepository`                | Graph snapshots, executions, results, controls, and budgets                     | `execution_graph/repository.rs`  |
| `GraphProposalRepository`        | Proposal versions, approval, publication, and replies                           | `execution_graph/proposal.rs`    |
| `SessionDocumentRepository`      | The session document and its entries                                            | `session_document.rs`            |
| `SessionOrchestrationRepository` | The orchestration row, directives, pool extensions, events, and automatic turns | `session_orchestration.rs`       |

## Remote Control Messages

Remote control serves these graph messages to paired devices; the schema is
`crates/ag-remote/schema/remote_protocol.json`.

| `method`                  | Required fields                                | Optional fields                                                    | Capability       |
| ------------------------- | ---------------------------------------------- | ------------------------------------------------------------------ | ---------------- |
| `get_session_graphs`      | `session_id`                                   | `graph_id`, `node_id`, `known`                                     | `graphs`         |
| `act_on_session_graph`    | `action`, `graph_id`, `session_id`, `snapshot` | `additional_calls`, `budget_id`, `message`, `node_id`, `output_id` | `graph_actions`  |
| `generate_graph_proposal` | `message`, `session_id`                        |                                                                    | `graph_proposal` |
| `answer_questions`        | `answers`, `session_id`                        | `graph_question_target`                                            | None named       |
| `send_message`            | `message`, `session_id`                        | `images`, with the `images` capability                             | None named       |

`action` is `accept`, `cancel`, `extend_budget`, `reply`, `resume`, or `retry`. The
`graphs` response carries `graph`, `graphs`, `proposal`, `version`, and `unchanged`. A
session snapshot carries `graph`, the graph summary; `graph_questions`; and
`graph_question_target`, which `answer_questions` echoes. A device's message answers a
waiting graph item first, as the session API does.
