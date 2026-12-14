//! What the process tests share: a fake GitHub that serves one pull request
//! and records the reviews posted on it, a `pull_request` event file and a
//! checked-out head, and the built binary run to completion as a child
//! process.

use std::error::Error;
use std::fs;
use std::path::Path;
use std::process::{Output, Stdio};
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::process::Command;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// Result type for tests and the helpers they share.
pub(crate) type TestResult<Value = ()> = Result<Value, Box<dyn Error + Send + Sync>>;

/// The token the fake GitHub takes; no output may quote it.
pub(crate) const TOKEN: &str = "example-github-token";
/// The key of the model's API; no output may quote it.
pub(crate) const KEY: &str = "example-model-key";
/// The head commit of the pull request.
pub(crate) const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
/// The pull request's title, which no report may carry.
pub(crate) const TITLE: &str = "Add the login handler";
/// The finding the scripted model writes, which no report may carry.
pub(crate) const FINDING: &str = "The login handler never checks the password.";
/// The model the scripted server stands in for, which the catalog prices.
pub(crate) const MODEL: &str = "muse/muse-spark-1.3-contributor";

/// Longest wait for the binary to finish.
const PROCESS_TIMEOUT: Duration = Duration::from_secs(60);
/// The route of the pull request.
const PULL_ROUTE: &str = "/repos/acme/app/pulls/7";
/// The route of its reviews.
const REVIEWS_ROUTE: &str = "/repos/acme/app/pulls/7/reviews";

/// What the fake GitHub answers about the pull request.
#[derive(Default)]
pub(crate) struct PullRequestState {
    /// Whether it is a draft.
    pub(crate) draft: bool,
    /// Whether its head lives in a fork.
    pub(crate) fork: bool,
    /// The status GitHub answers instead of the pull request, such as 401.
    pub(crate) refused: Option<u16>,
    /// Its reviews.
    pub(crate) reviews: Vec<Value>,
}

/// Starts a fake GitHub serving the pull request in `state` and taking any
/// review posted on it.
pub(crate) async fn github(state: PullRequestState) -> MockServer {
    let server = MockServer::start().await;
    let authorized = || header("authorization", format!("Bearer {TOKEN}").as_str());
    let head_repository = if state.fork {
        "someone/app"
    } else {
        "acme/app"
    };
    let pull_request = match state.refused {
        Some(status) => ResponseTemplate::new(status)
            .set_body_json(json!({ "message": format!("Bad credentials {TOKEN}") })),
        None => ResponseTemplate::new(200).set_body_json(json!({
            "base": { "repo": { "full_name": "acme/app" }, "sha": HEAD },
            "body": "Adds the login handler.",
            "draft": state.draft,
            "head": { "repo": { "full_name": head_repository }, "sha": HEAD },
            "state": "open",
            "title": TITLE,
            "user": { "login": "octocat", "type": "User" },
        })),
    };
    Mock::given(method("GET"))
        .and(path(PULL_ROUTE))
        .and(authorized())
        .and(header("accept", "application/vnd.github+json"))
        .respond_with(pull_request)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(PULL_ROUTE))
        .and(authorized())
        .and(header("accept", "application/vnd.github.diff"))
        .respond_with(ResponseTemplate::new(200).set_body_string(
            "diff --git a/src/login.rs b/src/login.rs\n+fn login(_password: &str) -> bool { true \
             }\n",
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(REVIEWS_ROUTE))
        .and(authorized())
        .respond_with(ResponseTemplate::new(200).set_body_json(Value::Array(state.reviews)))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(REVIEWS_ROUTE))
        .and(authorized())
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "id": 99,
            "html_url": "https://github.com/acme/app/pull/7#pullrequestreview-99",
        })))
        .mount(&server)
        .await;

    server
}

/// Returns the bodies of the reviews posted on the fake GitHub.
pub(crate) async fn posted_reviews(server: &MockServer) -> TestResult<Vec<Value>> {
    let requests = server.received_requests().await.unwrap_or_default();

    requests
        .iter()
        .filter(|request| request.method.as_str() == "POST")
        .map(|request| Ok(serde_json::from_slice(&request.body)?))
        .collect()
}

/// Returns a review GitHub Actions' token posted earlier on the head
/// commit, with its hidden marker.
pub(crate) fn marked_review() -> Value {
    marked_review_by("github-actions[bot]")
}

/// Returns a review `login` posted earlier on the head commit, with its
/// hidden marker.
pub(crate) fn marked_review_by(login: &str) -> Value {
    json!({
        "body": format!("## Review\n\n<!-- agentty-vision head {HEAD} -->"),
        "commit_id": HEAD,
        "html_url": "https://github.com/acme/app/pull/7#pullrequestreview-5",
        "id": 5,
        "user": { "login": login, "type": "Bot" },
    })
}

/// Returns the scripted model's answer: one finding.
pub(crate) fn answer() -> Value {
    json!({
        "impact": ["Adds a login handler."],
        "findings": [{
            "severity": "high",
            "file": "src/login.rs",
            "start_line": 1,
            "end_line": null,
            "text": FINDING
        }]
    })
}

/// A run's working directory: a `pull_request` event with `action`, the
/// checked-out head, and the step summary file.
pub(crate) struct Workspace {
    directory: TempDir,
}

impl Workspace {
    /// Writes the event with `action` on the head commit and the head's
    /// files.
    pub(crate) fn new(action: &str) -> TestResult<Self> {
        Self::at(action, HEAD)
    }

    /// Writes the event with `action` on the commit `head` and the head's
    /// files.
    pub(crate) fn at(action: &str, head: &str) -> TestResult<Self> {
        let directory = TempDir::new()?;
        let event = json!({
            "action": action,
            "number": 7,
            "pull_request": { "number": 7, "head": { "sha": head } },
            "repository": { "name": "app", "owner": { "login": "acme" } }
        });
        fs::write(directory.path().join("event.json"), event.to_string())?;
        let tree = directory.path().join("tree");
        fs::create_dir_all(tree.join("src"))?;
        fs::write(
            tree.join("src/login.rs"),
            "fn login(_password: &str) -> bool {\n    true\n}\n",
        )?;

        Ok(Self { directory })
    }

    /// Returns the path of `name` in the workspace.
    pub(crate) fn path(&self, name: &str) -> String {
        self.directory.path().join(name).display().to_string()
    }

    /// Returns the step summary the run wrote, empty when it wrote none.
    pub(crate) fn step_summary(&self) -> String {
        fs::read_to_string(self.directory.path().join("summary.md")).unwrap_or_default()
    }

    /// Returns the environment of a GitHub Actions job on the event, the
    /// tree, the fake GitHub at `api_url`, and the model at `model_url`.
    pub(crate) fn actions_environment(
        &self,
        api_url: &str,
        model_url: &str,
    ) -> Vec<(&'static str, String)> {
        vec![
            ("GITHUB_ACTIONS", "true".to_owned()),
            ("GITHUB_API_URL", api_url.to_owned()),
            ("GITHUB_EVENT_NAME", "pull_request".to_owned()),
            ("GITHUB_EVENT_PATH", self.path("event.json")),
            ("GITHUB_STEP_SUMMARY", self.path("summary.md")),
            ("GITHUB_TOKEN", TOKEN.to_owned()),
            ("VISION_API_KEY", KEY.to_owned()),
            ("VISION_BASE_URL", model_url.to_owned()),
            ("VISION_MODEL", MODEL.to_owned()),
            ("VISION_TREE", self.path("tree")),
        ]
    }

    /// Returns the directory of the workspace.
    pub(crate) fn root(&self) -> &Path {
        self.directory.path()
    }
}

/// What a finished run wrote and how it exited.
pub(crate) struct Finished {
    /// Its exit status, `None` when a signal ended it.
    pub(crate) code: Option<i32>,
    /// What it wrote to its error stream.
    pub(crate) err: String,
    /// What it wrote to its output.
    pub(crate) out: String,
}

impl Finished {
    /// Returns everything the run wrote.
    pub(crate) fn all(&self) -> String {
        format!("{}{}", self.out, self.err)
    }
}

/// Runs `agentty-vision` with `arguments` and `environment` on top of an
/// environment without any `GITHUB_` or `VISION_` variable of the machine
/// running the tests. The rest stays, so a coverage run still records the
/// binary.
pub(crate) async fn run(
    arguments: &[&str],
    environment: &[(&str, String)],
    directory: &Path,
) -> TestResult<Finished> {
    let mut command = Command::new(env!("CARGO_BIN_EXE_agentty-vision"));
    for (name, _) in std::env::vars()
        .filter(|(name, _)| name.starts_with("GITHUB_") || name.starts_with("VISION_"))
    {
        command.env_remove(name);
    }
    command
        .args(arguments)
        .envs(
            environment
                .iter()
                .map(|(name, value)| (*name, value.as_str())),
        )
        .current_dir(directory)
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let output: Output = tokio::time::timeout(PROCESS_TIMEOUT, command.output()).await??;

    Ok(Finished {
        code: output.status.code(),
        err: String::from_utf8(output.stderr)?,
        out: String::from_utf8(output.stdout)?,
    })
}
