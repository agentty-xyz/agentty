+++
title = "Agent Definitions"
description = "Add or override the planner and implementer agents of graph proposals with Markdown files in your repository."
weight = 8
+++

Generated [graph proposals](@/docs/usage/graph-proposals.md) and the Task API choose
agents from a catalog of bundled `planner` and `implementer` definitions plus repository
definitions in `.agents/agents/<id>/agent.md`. A repository definition with a bundled ID
overrides it. Global definitions are not loaded.

<!-- more -->

Definitions use simple `key: value` frontmatter followed by Markdown instructions:

```markdown
---
id: planner
name: Project Planner
description: Plans changes for this project
enabled: true
permission-mode: read-only
---

Inspect the project and propose a concrete plan, including validation.
```

`id` defaults to the directory name; `name`, `description`, and the instruction body are
required. `enabled: false` hides an agent, including a bundled one. `permission-mode`
accepts `inherit` (default) or `read-only` and cannot expand session permissions.
Definitions inherit the session's provider and model (`model: inherit` is accepted).
Other model overrides, tool lists, hooks, MCP configuration, and Claude-specific fields
are unsupported and produce a diagnostic, so convert Claude YAML subagents to this
subset. Later edits affect only new proposals;
[Agent Definition](@/docs/core-components/durable-components/agent-definition.md) says
how definitions are captured and enforced.
