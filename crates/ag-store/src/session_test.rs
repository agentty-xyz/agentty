//! Unit tests for the session store, split by behavior.

#[path = "session_test/lifecycle_test.rs"]
mod lifecycle;

#[path = "session_test/fork_test.rs"]
mod fork;

#[path = "session_test/mapping_test.rs"]
mod mapping;

#[path = "session_test/model_test.rs"]
mod model;

#[path = "session_test/selection_test.rs"]
mod selection;

#[path = "session_test/staged_draft_test.rs"]
mod staged_draft;
