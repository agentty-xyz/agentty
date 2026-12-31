//! Unit tests for the SQLite database connection and repositories, split by
//! behavior.

#[path = "connection_test/connection_test.rs"]
mod connection;

#[path = "connection_test/contention_test.rs"]
mod contention;

#[path = "connection_test/migration_test.rs"]
mod migration;

#[path = "connection_test/schema_test.rs"]
mod schema;

#[path = "connection_test/session_test.rs"]
mod session;

#[path = "connection_test/message_test.rs"]
mod message;

#[path = "connection_test/title_test.rs"]
mod title;

#[path = "connection_test/metadata_test.rs"]
mod metadata;

#[path = "connection_test/usage_test.rs"]
mod usage;

#[path = "connection_test/operation_test.rs"]
mod operation;

#[path = "connection_test/setting_test.rs"]
mod setting;

#[path = "connection_test/review_test.rs"]
mod review;

#[path = "connection_test/activity_test.rs"]
mod activity;

#[path = "connection_test/project_test.rs"]
mod project;

#[path = "connection_test/support_test.rs"]
mod support;

#[path = "connection_test/remote_test.rs"]
mod remote;

#[path = "connection_test/legacy_support_test.rs"]
mod legacy_support;

#[path = "connection_test/platform_sign_in_data_test.rs"]
mod platform_sign_in_data;

#[path = "connection_test/remote_control_data_test.rs"]
mod remote_control_data;

#[path = "connection_test/sync_task_data_test.rs"]
mod sync_task_data;
