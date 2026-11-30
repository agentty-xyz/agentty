+++
title = "Graph Chat API"
description = "Reference for how a session's chat reaches its execution graphs: graph directives, the orchestrator brief, settlement events, and the other routes in."
weight = 7
+++

This page is the field-level reference for what crosses between a session's chat and its
[execution graphs](@/docs/core-components/durable-components/execution-graph.md). The
[Orchestrator](@/docs/core-components/execution-components/orchestrator.md) page
explains the behaviour;
[Graph Node API](@/docs/core-components/execution-components/graph-node-api.md) covers
what a node receives and returns, and the functions callers use.

## Round Trip

```mermaid
sequenceDiagram
  participant U as User
  participant C as Chat turn
  participant H as Host
  participant N as Node turn
  U->>H: chat message
  H->>C: prompt with orchestrator-status brief
  C->>H: response with graph_directives
  H->>H: record pending or refused, then apply
  H->>N: dispatch the started or resumed node
  N->>H: response, settled
  H->>U: [Graph] notice in chat
  U->>H: next chat message
  H->>C: brief with the settled event and outcomes
```

## Graph Directives

A session turn returns `graph_directives` in its `AgentResponse`. The host reads them
only from a turn whose request carried a brief; every other turn's are dropped. Every
key is always present: those the `kind` does not use are `null`, and `nodes` is `[]`.

| Field                                             | Type    | Meaning and bounds                                                                  |
| ------------------------------------------------- | ------- | ----------------------------------------------------------------------------------- |
| `kind`                                            | enum    | One of the eight kinds below                                                        |
| `graph`                                           | string  | A `handle` the brief lists, such as `graph-2`; `null` only for `start_graph`        |
| `node`                                            | string  | An `id` the brief lists for that graph, for the four node kinds                     |
| `label`                                           | string  | For `start_graph`: needs a letter or digit, cleaned to 48 characters                |
| `nodes`                                           | array   | For `start_graph` and `expand_graph`: 1 to 8 directive nodes; more makes it invalid |
| `text`                                            | string  | For `answer_node`: 1 to 2048 bytes once cleaned; `null` forwards the user's message |
| `calls`                                           | integer | For `extend_budget`: 1 to 100                                                       |
| Each directive node has these keys, all required: |         |                                                                                     |

| Field                     | Type            | Bounds and meaning                                                                                              |
| ------------------------- | --------------- | --------------------------------------------------------------------------------------------------------------- |
| `id`                      | string          | 1 to 32 lowercase letters, digits, and hyphens, starting with a letter or digit; unique in the graph            |
| `agent_id`                | string          | An `id` from the brief's `agents`                                                                               |
| `task`                    | string          | 1 to 4096 bytes; becomes the node's objective                                                                   |
| `depends_on`              | array of string | Nodes of this directive or, for `expand_graph`, listed nodes; each read as an input named after it              |
| `parent_id`               | string or null  | A top-level node of this directive or a listed one                                                              |
| `writes`                  | boolean         | `true` makes an `ExclusiveWrite` node with `SessionWorkflow` post-processing; `false` a `SharedRead` reader     |
| `shares_session_worktree` | boolean         | Read but overridden: every writer works in the session worktree (`ORCHESTRATOR_WRITERS_SHARE_SESSION_WORKTREE`) |

Every directive node is a task conversation answering with a session turn and produces
one output, `result`.

```json
{
  "calls": null, "graph": null, "kind": "start_graph", "label": "research", "node": null,
  "nodes": [{
    "agent_id": "researcher", "depends_on": [], "id": "map", "parent_id": null,
    "shares_session_worktree": false, "task": "Map the parser.", "writes": false
  }],
  "text": null
}
```

### Kinds

| Kind            | Host applies it through                                                                              | Refused when, besides an unknown graph or node                                                                                                                                    |
| --------------- | ---------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `start_graph`   | An `orchestrator:` proposal approved in one step, with a budget of the pool's calls left, at most 48 | `graph` is set; a node is invalid; the session's graphs would hold over 32 unsettled nodes; the pool has fewer calls than nodes; the user's own proposal is generating or waiting |
| `expand_graph`  | The same, appended at the revision the brief showed                                                  | A second expansion of the graph in the response; the graph changed or can take no more work; it was canceled                                                                      |
| `withdraw_node` | Command Gateway, `WithdrawExecutionGraphNode`                                                        | The node started                                                                                                                                                                  |
| `cancel_node`   | The user's confirmation, then the gateway                                                            | The node is not queued or running; the user is already asked                                                                                                                      |
| `answer_node`   | Command Gateway, `ContinueExecutionGraphNode` with `OrchestratorReply`                               | The node does not wait for an answer; the text is empty or too long; nothing to forward                                                                                           |
| `accept_output` | Command Gateway, `AcceptExecutionGraphResult`                                                        | The turn does not answer the user's own message; no output, or several, wait                                                                                                      |
| `resume_graph`  | Command Gateway, `ResumeExecutionGraph`                                                              | The graph is not paused                                                                                                                                                           |
| `extend_budget` | A store transaction allotting from the pool                                                          | `calls` out of range; the graph completed or was canceled; no single budget; the pool is short                                                                                    |

`cancel_node` is the only destructive kind, and it always waits for the user. A response
may carry at most 8 directives, at most 2 of them `start_graph` or `expand_graph`; the
host refuses the rest. An entry that does not parse becomes one invalid item
(`malformed`, `not_an_object`, or `too_many_nodes`) and is refused alone.

The chat hears refusals at two points, each as a `[Graph Refused]` notice:

- **When the turn is saved:** "The host refused N of this turn's M graph directive(s):",
  then one line per reason, `- <count> × \`<kind>\`:
  <reason>`, with the reasons of `DirectiveRefusal::reason`and`DirectiveNodeRefusal::reason\`,
  such as "the node started, so it can only be canceled". An invalid entry reads "a
  malformed directive" or "a directive with more than 8 nodes", and entries past the
  bound "N more past the limit of 8 per response".
- **When the host applies it:** "\`<kind>\` on <target>: <detail>", for the checks the
  table lists that need current state, such as the pool or the unsettled-node bound.

An applied directive writes a `[Graph]` notice with its detail. Every outcome reaches
the next brief's `outcomes`.

## Orchestrator Brief

The brief is one JSON object in an `orchestrator-status` block of the chat turn's
prompt, with the rules of each directive kind the host applies. Fields marked *node*
carry text a node, tool, or person wrote; the rest is host text. The host strips hidden
characters from every string and escapes it.

| Field                               | Type                                    | Bounds and meaning                                                                                                                      |
| ----------------------------------- | --------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| `agents`                            | array of `{id, description}`            | At most 16; `id` 64 characters, `description` 200                                                                                       |
| `graphs`                            | array of graphs                         | At most 8, oldest dropped first and counted in `omitted_graphs`                                                                         |
| `limits`                            | object                                  | `calls_allotted_by_chat`, `worktrees`, and `writers` as `{limit, used}`, and `writers_waiting`                                          |
| `notes`                             | array of `{author, text}` (*node*)      | Newest session document entries; 3 KiB of text in all                                                                                   |
| `outcomes`                          | array                                   | At most 8: `{detail, graph, kind, node, state}`, `state` one of `applied`, `awaiting_confirmation`, `declined`, `refused`               |
| `waiting`                           | array of `{graph, kind, node, text}`    | At most 8, counted in `omitted_waiting`; `kind` one of `confirmation`, `output`, `proposal`, `question`; `text` 500 characters (*node*) |
| `events`                            | array of `{excerpt, graph, kind, node}` | Only when present; at most 16, counted in `omitted_events`; see below                                                                   |
| `is_partial`                        | boolean                                 | Only when `true`: a graph changed while the host read it                                                                                |
| `omitted_graphs`, `omitted_waiting` | integer                                 | Always present                                                                                                                          |

A graph is `{calls_left, handle, name, nodes, omitted_nodes, revision, status}` with at
most 16 nodes; a settled graph lists only each node's `id` and `status`. A node is
`{id, status}` plus, when known, `agent`, `environment`, `parent`, `error` (200
characters, *node*), and `waiting` (300 characters). The whole object is held to 12 KiB
by shortening event excerpts, then dropping notes, agent descriptions, settled graphs'
nodes, and the oldest graphs, then shortening waiting texts.

```json
{
  "agents": [],
  "graphs": [{
    "calls_left": 12, "handle": "graph-1", "name": "research",
    "nodes": [{
      "agent": "planner", "environment": "session worktree",
      "error": "Build failed", "id": "first", "status": "failed"
    }],
    "omitted_nodes": 0, "revision": 1, "status": "blocked"
  }],
  "limits": {
    "calls_allotted_by_chat": {"limit": 200, "used": 48},
    "worktrees": {"limit": 10, "used": 10},
    "writers": {"limit": 2, "used": 2},
    "writers_waiting": 2
  },
  "notes": [], "omitted_graphs": 1, "omitted_waiting": 0, "outcomes": [], "waiting": []
}
```

## Settlement Events and Notices

An event is `{excerpt, graph, kind, node}`. `kind` is `node_succeeded`, `node_failed`,
`node_asked`, or `graph_settled`; `node` is `null` for `graph_settled`. `excerpt` is
what the node answered, why it failed, or what it asks (*node*), at most 1024 bytes and
an equal share of 4 KiB across the brief's events, and empty for a completed graph.

| Settlement                | Chat notice                                                                        |
| ------------------------- | ---------------------------------------------------------------------------------- |
| A node succeeded          | `[Graph]` "`<node>` of `<graph>` succeeded.", unless its output waits for approval |
| A node failed             | `[Graph]` "`<node>` of `<graph>` failed: <error>", the error cut to 200 characters |
| A node asked              | The node's own question notice                                                     |
| An output awaits approval | The output approval notice                                                         |
| A graph completed         | None; the next brief lists the event                                               |

## Other Routes In

| Route                        | How it reaches graphs                                                                                                                                                                                                        |
| ---------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `/graph` request             | `SessionService::generate_graph_proposal` with `GenerateGraphProposalRequest {id, request, session_id}`; the proposal run answers with a `GraphProposalResponse`, and only an approval of its exact version launches a graph |
| Reply to a pending proposal  | Answers to a clarification go to that version; any other reply is classified once by a read-only decision run as `Approve`, `Revise`, or `Cancel`                                                                            |
| Answer to a node's questions | `ContinueExecutionGraphNode` with `GraphNodeContinuation::Answer`                                                                                                                                                            |
| Reply to an output           | Classified once into accept or revise; revise reaches the node as `GraphNodeContinuation::Reply`                                                                                                                             |
| Orchestrated chat message    | Reaches the orchestrator unless `n` moved it to a waiting item                                                                                                                                                               |

A `GraphProposalResponse` is
`{"outcome": {"kind": "clarification", "questions": [...]}}` with 1 to 5 questions, or
`{"outcome": {"kind": "proposal", "proposal": {"nodes": [...], "target": {...}}}}`. Each
proposal node has `agent_id`, `dependencies` (`node_id` and a `gate` of kind
`execution_succeeded`, `result_validated`, or `result_accepted`), `execution`
(`context`, `post_processing`, `response_profile`, `workspace_access`), `id`, `inputs`,
`objective`, `outputs`, and optional `environment` (`shared` or `standalone`) and
`parent_id`. The `target` is `{graph_id, kind, label, revision}` with `kind` `new_graph`
or `expansion`. A proposal holds at most 16 nodes, 32 edges, and 65,536 bytes.
