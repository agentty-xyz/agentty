//! Unit tests for the `GitHub` review-request adapter, split by behavior.

#[path = "github_test/attention_test.rs"]
mod attention_test;
#[path = "github_test/comment_test.rs"]
mod comment_test;
#[path = "github_test/head_test.rs"]
mod head_test;
#[path = "github_test/merge_test.rs"]
mod merge_test;
#[path = "github_test/metadata_test.rs"]
mod metadata_test;
#[path = "github_test/parse_test.rs"]
mod parse_test;
#[path = "github_test/request_test.rs"]
mod request_test;
#[path = "github_test/stack_test.rs"]
mod stack_test;
#[path = "github_test/support_test.rs"]
mod support_test;
