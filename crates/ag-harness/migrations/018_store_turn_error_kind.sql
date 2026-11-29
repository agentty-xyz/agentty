-- Stopped turns record the stored name of their error kind: its snake_case
-- name, followed by `:` and the limit for `budget_exhausted`. Failed turns
-- used to record the `Debug` form of their telemetry label and turns
-- interrupted mid-tool its telemetry name; both are rewritten to the kind
-- they read as. The `interrupted` marker of an expired lease and unknown
-- values are kept.
WITH mapping (old, new) AS (
    VALUES
        ('Cancelled', 'cancelled'),
        ('Tool', 'tool_failed'),
        ('ApprovalTimeout', 'approval_timeout'),
        ('ContextBudget', 'context_overflow'),
        ('RepeatedToolCalls', 'repetition'),
        ('RunLimit(ModelRequests)', 'budget_exhausted:model_requests'),
        ('RunLimit(ToolCalls)', 'budget_exhausted:tool_calls'),
        ('RunLimit(Tokens)', 'budget_exhausted:tokens'),
        ('RunLimit(WallTime)', 'budget_exhausted:wall_time'),
        ('RunLimit(Cost)', 'budget_exhausted:cost'),
        ('BudgetLedger(ModelRequests)', 'budget_exhausted:model_requests'),
        ('BudgetLedger(ToolCalls)', 'budget_exhausted:tool_calls'),
        ('BudgetLedger(Tokens)', 'budget_exhausted:tokens'),
        ('BudgetLedger(WallTime)', 'budget_exhausted:wall_time'),
        ('BudgetLedger(Cost)', 'budget_exhausted:cost'),
        ('RepositoryRequired', 'config'),
        ('ComparisonRepositoryMismatch', 'config'),
        ('Session', 'store'),
        ('SandboxUnavailable', 'sandbox_unavailable'),
        ('Model(Request)', 'other'),
        ('Model(Transport)', 'transport'),
        ('Model(Provider)', 'other'),
        ('Model(ContextOverflow)', 'context_overflow'),
        ('Model(InvalidProviderResponse)', 'invalid_output'),
        ('Model(InvalidResponse)', 'invalid_output'),
        ('Model(UnsupportedOutput)', 'config'),
        ('Model(UnsupportedInput)', 'config'),
        ('Model(ResponseTooLarge)', 'invalid_output'),
        ('Model(InvalidOutput)', 'invalid_output'),
        ('Model(InvalidToolCall)', 'invalid_output'),
        ('tool_execution_error', 'tool_failed'),
        ('context_budget_exceeded', 'context_overflow'),
        ('repeated_tool_calls', 'repetition'),
        ('run_limit_model_requests', 'budget_exhausted:model_requests'),
        ('run_limit_tool_calls', 'budget_exhausted:tool_calls'),
        ('run_limit_tokens', 'budget_exhausted:tokens'),
        ('run_limit_wall_time', 'budget_exhausted:wall_time'),
        ('budget_ledger_model_requests', 'budget_exhausted:model_requests'),
        ('budget_ledger_tool_calls', 'budget_exhausted:tool_calls'),
        ('budget_ledger_tokens', 'budget_exhausted:tokens'),
        ('budget_ledger_wall_time', 'budget_exhausted:wall_time'),
        ('budget_ledger_cost', 'budget_exhausted:cost'),
        ('repository_required', 'config'),
        ('comparison_repository_mismatch', 'config'),
        ('session_error', 'store'),
        ('request_error', 'other'),
        ('transport_error', 'transport'),
        ('provider_error', 'other'),
        ('invalid_provider_response', 'invalid_output'),
        ('invalid_response', 'invalid_output'),
        ('response_too_large', 'invalid_output'),
        ('invalid_tool_call', 'invalid_output'),
        ('unsupported_output', 'config'),
        ('unsupported_input', 'config')
)
UPDATE session_turn
SET error_type = (SELECT mapping.new FROM mapping WHERE mapping.old = session_turn.error_type)
WHERE error_type IN (SELECT old FROM mapping);
