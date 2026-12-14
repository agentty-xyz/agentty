//! Crate-wide test support: the flags of a review that the tests of the
//! settings and the run start from, set field by field so those tests read
//! nothing of this process's environment. Only the tests that parse a
//! command line resolve its environment variables.

use std::path::{Path, PathBuf};

use crate::config::Review;

/// The model key the flags set; no output may quote it.
pub(crate) const KEY: &str = "example-model-key";

/// The flags of a review of the event file `event.json` over `tree`, on an
/// `anthropic` model with a key, with every limit at its default.
pub(crate) fn review(tree: &Path) -> Review {
    Review {
        actions: vec!["opened".to_owned()],
        annotate: false,
        api_key: Some(KEY.to_owned()),
        approve: false,
        base_url: None,
        context_tokens: 128_000,
        cost_limit: 250_000,
        dry_run: false,
        event: Some(PathBuf::from("event.json")),
        event_name: Some("pull_request".to_owned()),
        github_api_url: "https://api.github.com".to_owned(),
        github_token: Some("example-token".to_owned()),
        head_sha: None,
        max_diff_bytes: 1_048_576,
        max_turns: 24,
        model: Some("anthropic/claude-example".to_owned()),
        notice: None,
        pull_request: None,
        repository: None,
        reviewer: "github-actions[bot]".to_owned(),
        step_summary: None,
        time_limit: 540,
        tree: Some(tree.to_path_buf()),
    }
}
