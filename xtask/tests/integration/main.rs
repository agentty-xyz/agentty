//! Process-level contracts of the `xtask` commands and of the hooks, scripts,
//! and CI steps they back, linked as one test binary.
//!
//! Each module is named after the test file it replaced, and `support` holds
//! the shared fixtures.

mod affected_clippy;
mod api_doc;
mod cc_wrapper;
mod check_coverage;
mod check_execution_boundary;
mod check_instruction;
mod check_inventory;
mod check_layout;
mod check_manifest;
mod check_migration;
mod check_module_router;
mod check_standard;
mod compiler_cache_export;
mod coverage_hook;
mod design_token;
mod e2e_container;
mod forge_text;
mod format_changed;
mod harness_feature_hooks;
mod harness_sandbox_filter;
mod harness_sandbox_runner;
mod own_feature;
mod prepare_hooks;
mod publish_order;
mod reported_checks;
mod rustc_wrapper;
mod sandbox_profile;
mod slow_test;
mod slow_test_hook;
mod sonar_issue_gate;
mod support;
mod sync_image_filter;
mod test_focused;
mod timing;
mod timing_workflow;
mod validation;
mod worktree_gc;
