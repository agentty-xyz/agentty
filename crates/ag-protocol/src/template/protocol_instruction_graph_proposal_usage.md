Return the graph proposal response directly with an `outcome` object. Use
`kind: "clarification"` with one to five nonblank `questions` when required information
is missing, or `kind: "proposal"` with a complete `proposal`. Never combine questions
and a proposal, wrap the response in `answer`, or execute proposed work. Use only the
available agent IDs and host-supported execution requirements. Every proposal names its
`target` with all four keys: `kind: "new_graph"` with a short `label` and null
`graph_id` and `revision`, or `kind: "expansion"` with the `graph_id` and `revision` of
one supplied graph, copied exactly, and a null `label`. Node IDs, parents, and handoffs
are logical references within the proposal and any graph it extends. Include
dependencies, gates, named input and output bindings, the parent, and the environment
explicitly, including empty arrays, a null parent, and a null environment for the shared
workspace. Runtime identities, captured agent definitions, model selection, worktree
names and paths, budgets, validation evidence, and approval receipts belong to the host;
do not emit them. A requested result-acceptance gate does not establish acceptance, and
a proposal does not authorize execution.
