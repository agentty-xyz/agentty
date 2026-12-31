# Domain Layer

Pure Agentty-specific entities, policies, and display-neutral projections.

- Reuse selection and session models from `ag-session`, execution settings from
  `ag-contracts`, and CLI discovery metadata from `ag-session`; do not create competing
  domain types.
- Update `docs/site/content/docs/agents/backends.md` for visible provider/model changes,
  `docs/site/content/docs/agents/harness-agent.md` when they touch the harness agent,
  and `docs/site/content/docs/usage/workflow.md` for session lifecycle or size changes.
