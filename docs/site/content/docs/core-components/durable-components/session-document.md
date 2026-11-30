+++
title = "Session Document"
description = "Shared notes that a session's graph nodes read and add to."
weight = 11
+++

A Session Document is one text per
[session](@/docs/core-components/durable-components/session.md) that the
task-conversation nodes of its
[execution graphs](@/docs/core-components/durable-components/execution-graph.md) read
and add to. It holds shared notes only, such as findings, decisions, and hand-offs;
graph structure, executions, and evidence stay in the graph's own records.

## Connections

```mermaid
flowchart LR
  S[Session] -->|owns| D[Session Document]
  N[Graph node] -->|reads at admission| D
  N -->|response notes append| E[Entry]
  D -->|one per write| E
  B[Orchestrator brief] -->|reads newest entries| D
```

## Records

- **Document:** the current body and its version. A session that never wrote one reads
  as an empty document at version zero.
- **Entry:** one accepted write with its author (the graph, node, and execution that
  returned the note, or the user; storage also accepts the session's main chat, which
  writes nothing yet), its kind (a note appended to the body or a replacement of the
  whole body), its text, and its time. Storage refuses an author whose execution does
  not match its kind, and empty identifiers. A note's section in the body starts with a
  heading that names its version and author; nodes read entries, not the body. An empty
  replacement by the user clears the document.

## Guarantees

- Every write is one transaction, which serves as the document's lock. An append takes
  the next version, so concurrent appends from overlapping nodes all land, in commit
  order.
- Replacing the body requires the expected current version and changes nothing on a
  mismatch.
- A note is at most 2 KiB (`SESSION_DOCUMENT_NOTE_MAX_BYTES`) and the body at most 32
  KiB (`SESSION_DOCUMENT_BODY_MAX_BYTES`), its headings included. A write over either
  bound is refused whole; storage never shortens or drops part of it.
- One response adds at most five notes (`SESSION_DOCUMENT_NOTES_PER_RESPONSE`). Storage
  strips characters that render as nothing from every note and body before checking its
  size.
- An execution adds notes once: after it wrote any entry, a redelivered response adds
  nothing, even with different notes.
- The document persists across all graphs of the session until the user clears it.
- Deleting the owning session deletes its document and entries.

## Reading and Writing

- At admission, a task-conversation node's prompt carries the entries since the newest
  replacement as a fenced JSON array: the host writes each entry's version, author, and
  kind, and only `text` is the author's, escaped so it can close no tag and form no
  mention or image placeholder.
- The entries fit 16 KiB, each counted as its raw text plus a fixed overhead. Past it
  the oldest are left out whole, except that an opening replacement keeps its newest
  part, and the host says what it left out and whether the document is full.
- A document that cannot be read fails no node: the node runs without it, and one
  warning per graph says so.
- The prompt invites up to five notes through the response's `notes` field. Notes stay
  out of the saved response and of the output that bound consumers read.
- The host publishes notes after the turn's effects succeed, when it asked no questions,
  and before the node settles, attributing each to the execution. A failed, canceled, or
  asking turn publishes nothing; a cancel or failure while the node settles can leave
  published notes in place.
- Each retry or continuation is a new execution, which may publish similar notes again.
  Notes the document refuses become one session notice, and a write failure leaves a
  warning instead of failing the node. A crash between the saved response and
  publication loses that turn's notes.
- Fresh utility nodes neither read the document nor add to it.
  `SessionService::get_session_document` reads it for hosts.

See [Execution Graphs](@/docs/architecture/execution-graphs.md#session-document) for why
nodes read entries rather than the body.
