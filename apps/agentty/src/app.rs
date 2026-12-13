//! App module router.
//!
//! This parent module intentionally exposes child modules and re-exports app
//! orchestration types and functions.

mod api_key;
mod assist;
pub(crate) mod at_mention_task;
mod automatic_turn;
mod branch_publish;
pub(crate) mod cargo_cache;
mod chatgpt_sign_in;
mod command_gateway;
mod composer_draft;
mod core;
mod diff_prompt;
mod error;
mod execution_graph;
mod graph_activity;
mod graph_api;
mod graph_budget;
mod graph_chat;
mod graph_node_reply;
mod graph_output_decision;
mod graph_output_reply;
mod graph_proposal;
mod graph_proposal_chat;
mod graph_proposal_decision;
mod graph_proposal_reply;
pub(crate) mod graph_question;
mod graph_reply;
mod graph_reply_decision;
mod graph_snapshot;
pub(crate) mod graph_view;
mod link_copy;
mod merge_queue;
mod message_admission;
mod node_check_follow_up;
mod node_commit;
mod node_follow_up;
mod node_mark_ready;
mod node_publish_consent;
mod node_pull_request;
mod node_pull_request_sync;
mod orchestration_event;
mod orchestration_reconcile;
pub(crate) mod orchestrator;
pub(crate) mod orchestrator_brief;
pub(crate) mod platform;
pub(crate) mod platform_sign_in;
pub(crate) mod platform_sync;
mod poll_schedule;
mod project;
mod project_catalog;
mod project_page;
mod project_remote;
pub(crate) mod prompt_intent;
mod reducer;
mod remote_confirmation;
pub(crate) mod remote_control;
pub(crate) mod restart;
mod review;
mod review_diff;
mod review_files;
mod review_follow_up;
mod review_graph;
mod review_prompt;
mod review_request;
mod review_request_merge;
mod review_resume;
mod review_rules;
mod review_watch;
mod review_watch_config;
mod service;
pub(crate) mod session;
mod session_api;
mod session_creation;
mod session_diff;
mod session_document;
mod session_runtime;
pub mod session_state;
pub(crate) mod session_usage;
pub(crate) mod setting;
pub(crate) mod spawn;
mod startup;
mod sync;
pub(crate) mod sync_project;
pub(crate) mod sync_queue;
pub(crate) mod tab;
pub(crate) mod task;
pub(crate) mod trajectory;
mod view;

pub use core::{AGENTTY_HARNESS_DIR, AGENTTY_WT_DIR, App, UpdateStatus};
pub(crate) use core::{AppEvent, AppRuntimeEvent, DirectiveBatch, NodeRestackFixer};

pub use error::AppError;
pub(crate) use graph_activity::is_graph_lease_kind;
pub use platform::platform_instance_name;
pub use project::ProjectManager;
pub(crate) use review::ReviewCacheEntry;
pub use service::AppServices;
pub use session::{SessionError, SessionManager, SessionState};
pub(crate) use session_diff::SessionDiffUpdate;
pub(crate) use session_runtime::{
    LocalQuery, ProjectQuery, SessionQuery, SessionRuntimeCommand, SessionRuntimeHandle,
};
pub use setting::SettingsManager;
pub(crate) use sync::{ProjectSyncPhase, ProjectSyncStatus};
pub use tab::{Tab, TabManager};
pub(crate) use task::TaskService;
pub(crate) use view::AppViewSnapshot;

#[cfg(test)]
#[path = "app_test_support_test.rs"]
pub(crate) mod test_support;
