//! Unit suites grouped by behavior.

#[path = "server_test/support_test.rs"]
mod support;

#[path = "server_test/address_test.rs"]
mod address;

#[path = "server_test/closing_test.rs"]
mod closing;

#[path = "server_test/unread_test.rs"]
mod unread;
