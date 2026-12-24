//! Unit tests for agent prompt preparation, split by behavior.

#[path = "prompt_test/attachment_test.rs"]
mod attachment;
#[path = "prompt_test/decision_test.rs"]
mod decision;
#[path = "prompt_test/format_test.rs"]
mod format;
#[path = "prompt_test/instruction_test.rs"]
mod instruction;
#[path = "prompt_test/milestone_test.rs"]
mod milestone;
#[path = "prompt_test/orchestrator_test.rs"]
mod orchestrator;
#[path = "prompt_test/support_test.rs"]
mod support;
#[path = "prompt_test/task_context_test.rs"]
mod task_context;
