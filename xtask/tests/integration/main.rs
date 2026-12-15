//! Process-level contracts of the `xtask` commands, linked as one test binary.
//!
//! Each module holds the contracts of one command, and `cargo nextest` names a
//! test by that module.

mod affected_clippy;
mod api_doc;
mod check_coverage;
mod check_execution_boundary;
mod check_instruction;
mod check_layout;
mod check_manifest;
mod check_migration;
mod check_module_router;
mod check_standard;
mod coverage_hook;
mod design_token;
mod e2e_container;
mod forge_text;
mod format_changed;
mod harness_feature_hooks;
mod harness_sandbox_filter;
mod publish_order;
mod rustc_wrapper;
mod sandbox_profile;
mod slow_test;
mod sonar_issue_gate;
mod support;
mod test_focused;
mod timing;
mod timing_workflow;
mod validation;
mod worktree_gc;
