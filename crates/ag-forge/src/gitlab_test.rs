//! Unit tests for the `GitLab` review-request adapter, split by behavior.

#[path = "gitlab_test/attention_test.rs"]
mod attention_test;
#[path = "gitlab_test/checks_test.rs"]
mod checks_test;
#[path = "gitlab_test/comment_test.rs"]
mod comment_test;
#[path = "gitlab_test/head_test.rs"]
mod head_test;
#[path = "gitlab_test/metadata_test.rs"]
mod metadata_test;
#[path = "gitlab_test/parse_test.rs"]
mod parse_test;
#[path = "gitlab_test/request_test.rs"]
mod request_test;
#[path = "gitlab_test/review_target_test.rs"]
mod review_target_test;
#[path = "gitlab_test/support_test.rs"]
mod support_test;
#[path = "gitlab_test/versions_test.rs"]
mod versions_test;
