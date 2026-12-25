//! The pull request a review reads and the review it posts, through
//! GitHub's REST API with a token.
//!
//! [`PullRequestHost`] is the port a program depends on, and
//! [`GithubClient`] its adapter: a bearer token, such as the `GITHUB_TOKEN`
//! of a GitHub Actions job, and an API base URL, `https://api.github.com` or
//! a GitHub Enterprise Server's `https://<host>/api/v3`. It reads the pull
//! request and its diff, finds an earlier review of the same head commit by
//! its hidden marker, and posts a `COMMENT` or `APPROVE` review.
//!
//! It holds no GitHub App identity, JWT, or check-run code: under GitHub
//! Actions the workflow job is the check.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use reqwest::header::{ACCEPT, HeaderMap, HeaderValue, RETRY_AFTER, USER_AGENT};
use reqwest::redirect::Policy;
use reqwest::{RequestBuilder, Response, StatusCode, Url};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::BoxError;
use crate::model::is_direct_url;
use crate::render::{self, HeadSha};

/// Reviews one page of a pull request's reviews holds.
const REVIEW_PAGE_SIZE: usize = 100;
/// Pages of reviews a search for a marked review reads at most: 3,000
/// reviews.
const MAX_REVIEW_PAGES: usize = 30;
/// The REST API version every request asks for.
const API_VERSION: &str = "2022-11-28";
/// The media type of GitHub's JSON answers.
const JSON_MEDIA_TYPE: &str = "application/vnd.github+json";
/// The media type of a pull request's unified diff.
const DIFF_MEDIA_TYPE: &str = "application/vnd.github.diff";
/// The user agent GitHub requires on every request.
const CLIENT_NAME: &str = "agentty-vision";
/// The longest one request may take, its body included.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
/// The wait GitHub asks for after a rate limit that says no other.
const DEFAULT_RATE_LIMIT_WAIT: Duration = Duration::from_secs(60);

/// The pull request a review addresses.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullRequestRef {
    /// The number of the pull request in its repository.
    pub number: u64,
    /// The account that owns the repository.
    pub owner: String,
    /// The repository's name, without its owner.
    pub repository: String,
}

/// What a program reads about a pull request before reviewing it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PullRequest {
    /// The account that opened it, `None` once that account is deleted.
    pub author: Option<Author>,
    /// Its description, empty when it has none.
    pub description: String,
    /// Whether it is a draft.
    pub draft: bool,
    /// Whether its head lives in another repository than its base, or in one
    /// that no longer exists.
    pub from_fork: bool,
    /// The commit it would merge.
    pub head_sha: HeadSha,
    /// Whether it is still open.
    pub open: bool,
    /// Its title.
    pub title: String,
}

/// The account that opened a pull request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Author {
    /// Whether it is a bot.
    pub bot: bool,
    /// Its login.
    pub login: String,
}

/// A pull request's diff.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Diff {
    /// The unified diff.
    Text(String),
    /// GitHub would not render the diff because it is too large.
    TooLarge,
}

/// The event a review posts as.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ReviewEvent {
    /// A comment, which neither approves nor blocks the pull request.
    #[default]
    Comment,
    /// An approval. Under GitHub Actions' token it needs the repository or
    /// organization to let Actions approve pull requests.
    Approve,
}

/// A review on GitHub.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize)]
pub struct PostedReview {
    /// GitHub's identifier of the review.
    pub id: u64,
    /// The review's page.
    #[serde(rename = "html_url")]
    pub url: String,
}

/// Why a request to GitHub failed.
#[derive(Debug, thiserror::Error)]
pub enum GithubError {
    /// GitHub answered with a rate limit: `429`, or `403` with its
    /// rate-limit headers or its secondary-limit message.
    #[error("GitHub rate-limited {request} with {status}")]
    RateLimited {
        /// What the request did.
        request: &'static str,
        /// When GitHub's window resets, when no requests remain in it.
        resets_at: Option<SystemTime>,
        /// How long GitHub asked to wait, when it said.
        retry_after: Option<Duration>,
        /// The status GitHub answered.
        status: u16,
    },
    /// GitHub answered another error status.
    #[error("GitHub answered {status} to {request}")]
    Refused {
        /// What the request did.
        request: &'static str,
        /// The status GitHub answered.
        status: u16,
    },
    /// The request did not reach GitHub, or its answer did not arrive whole.
    #[error("GitHub could not be reached to {request}: {source}")]
    Unreachable {
        /// What the request did.
        request: &'static str,
        /// What went wrong on the way.
        #[source]
        source: BoxError,
    },
    /// GitHub's answer is not what the request expects.
    #[error("GitHub's answer to {request} could not be read: {detail}")]
    Malformed {
        /// What was wrong with it.
        detail: String,
        /// What the request did.
        request: &'static str,
    },
}

impl GithubError {
    /// Returns whether trying the request again later may succeed: a rate
    /// limit, a server error, or a request that never got its answer.
    ///
    /// A transient failure of [`PullRequestHost::post_review`] may still
    /// have posted the review, so look for it with
    /// [`PullRequestHost::marked_review`] before posting it again.
    pub fn is_transient(&self) -> bool {
        match self {
            Self::RateLimited { .. } | Self::Unreachable { .. } => true,
            Self::Refused { status, .. } => *status >= 500,
            Self::Malformed { .. } => false,
        }
    }

    /// Returns how long GitHub asks to wait at `now` before trying a
    /// rate-limited request again: its `retry-after`, else the time until
    /// its window resets, else one minute. Returns `None` for any other
    /// failure.
    pub fn rate_limit_wait(&self, now: SystemTime) -> Option<Duration> {
        let Self::RateLimited {
            resets_at,
            retry_after,
            ..
        } = self
        else {
            return None;
        };

        Some(retry_after.unwrap_or_else(|| {
            resets_at.map_or(DEFAULT_RATE_LIMIT_WAIT, |resets_at| {
                resets_at.duration_since(now).unwrap_or_default()
            })
        }))
    }
}

/// Why a [`GithubClient`] could not be built.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The API base URL is not an `http` or `https` URL.
    #[error("the GitHub API URL `{0}` is not an http or https URL")]
    InvalidApiUrl(String),
    /// The HTTP client could not be built.
    #[error("the HTTP client could not be built: {0}")]
    Build(#[source] reqwest::Error),
}

/// Reads a pull request and posts its review.
#[cfg_attr(any(test, feature = "test-utils"), mockall::automock)]
#[async_trait]
pub trait PullRequestHost: Send + Sync {
    /// Returns what a program reads about `pull_request`.
    ///
    /// # Errors
    /// Returns [`GithubError`] when GitHub cannot be read.
    async fn pull_request(&self, pull_request: &PullRequestRef)
    -> Result<PullRequest, GithubError>;

    /// Returns the diff of `pull_request`.
    ///
    /// # Errors
    /// Returns [`GithubError`] when GitHub cannot be read.
    async fn diff(&self, pull_request: &PullRequestRef) -> Result<Diff, GithubError>;

    /// Returns the earliest review of `pull_request` that `reviewer`, a
    /// login, posted on `head` with the hidden marker of `head`, if any.
    ///
    /// # Errors
    /// Returns [`GithubError`] when GitHub cannot be read.
    async fn marked_review(
        &self,
        pull_request: &PullRequestRef,
        head: &HeadSha,
        reviewer: &str,
    ) -> Result<Option<PostedReview>, GithubError>;

    /// Posts `body` as a review of `head` on `pull_request` with `event`,
    /// ending with the hidden marker of `head`.
    ///
    /// # Errors
    /// Returns [`GithubError`] when GitHub refuses the review. When the
    /// error [is transient](GithubError::is_transient), GitHub may have
    /// posted the review even so: call [`Self::marked_review`] before
    /// posting again.
    async fn post_review(
        &self,
        pull_request: &PullRequestRef,
        head: &HeadSha,
        body: &str,
        event: ReviewEvent,
    ) -> Result<PostedReview, GithubError>;
}

/// [`PullRequestHost`] over GitHub's REST API with a bearer token.
pub struct GithubClient {
    api: Url,
    client: reqwest::Client,
    token: String,
}

impl GithubClient {
    /// Returns the client of the REST API at `api_url` that authenticates
    /// with `token`. An API over plain `http` on this machine is reached
    /// without a proxy.
    ///
    /// # Errors
    /// Returns [`ClientError`] when `api_url` is not an `http` or `https`
    /// URL, or the HTTP client cannot be built.
    pub fn new(api_url: &str, token: impl Into<String>) -> Result<Self, ClientError> {
        Self::with_builder(api_url, token.into(), reqwest::Client::builder())
    }

    /// Returns the client of [`Self::new`], built from `builder`.
    fn with_builder(
        api_url: &str,
        token: String,
        builder: reqwest::ClientBuilder,
    ) -> Result<Self, ClientError> {
        let api = Url::parse(api_url)
            .ok()
            .filter(|url| matches!(url.scheme(), "http" | "https") && !url.cannot_be_a_base())
            .ok_or_else(|| ClientError::InvalidApiUrl(api_url.to_owned()))?;
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-github-api-version",
            HeaderValue::from_static(API_VERSION),
        );
        headers.insert(USER_AGENT, HeaderValue::from_static(CLIENT_NAME));
        let mut builder = builder.default_headers(headers).timeout(REQUEST_TIMEOUT);
        if is_direct_url(api.as_str()) {
            // Such a client follows no redirect to a URL that a configured
            // proxy would serve.
            builder = builder.no_proxy().redirect(Policy::custom(|attempt| {
                if is_direct_url(attempt.url().as_str()) {
                    Policy::default().redirect(attempt)
                } else {
                    attempt.stop()
                }
            }));
        }
        let client = builder.build().map_err(ClientError::Build)?;

        Ok(Self { api, client, token })
    }

    /// Returns the URL of `pull_request`'s resource, followed by `tail`.
    fn url(&self, pull_request: &PullRequestRef, tail: &[&str]) -> Url {
        let mut url = self.api.clone();
        // `new` refused a URL that cannot take a path, so this always
        // appends; each segment is percent-encoded.
        let _ = url.path_segments_mut().map(|mut segments| {
            segments
                .pop_if_empty()
                .extend(["repos", &pull_request.owner, &pull_request.repository])
                .extend(["pulls", &pull_request.number.to_string()])
                .extend(tail);
        });

        url
    }

    /// Sends `request` with the token, asking for `accept`, and returns
    /// GitHub's answer, whatever its status.
    async fn send(
        &self,
        request: &'static str,
        builder: RequestBuilder,
        accept: &'static str,
    ) -> Result<Response, GithubError> {
        builder
            .bearer_auth(&self.token)
            .header(ACCEPT, accept)
            .send()
            .await
            .map_err(|source| GithubError::Unreachable {
                request,
                source: source.into(),
            })
    }

    /// Sends `request` and decodes its successful JSON answer.
    async fn json<Value: DeserializeOwned>(
        &self,
        request: &'static str,
        builder: RequestBuilder,
    ) -> Result<Value, GithubError> {
        let response = self.send(request, builder, JSON_MEDIA_TYPE).await?;
        let text = text(request, successful(request, response).await?).await?;

        serde_json::from_str(&text).map_err(|error| GithubError::Malformed {
            detail: error.to_string(),
            request,
        })
    }
}

#[async_trait]
impl PullRequestHost for GithubClient {
    async fn pull_request(
        &self,
        pull_request: &PullRequestRef,
    ) -> Result<PullRequest, GithubError> {
        const REQUEST: &str = "read the pull request";
        let url = self.url(pull_request, &[]);
        let response: PullRequestResponse = self.json(REQUEST, self.client.get(url)).await?;
        let head_sha =
            HeadSha::parse(&response.head.sha).ok_or_else(|| GithubError::Malformed {
                detail: "the head commit is not a commit hash".to_owned(),
                request: REQUEST,
            })?;
        let from_fork = match (&response.head.repo, &response.base.repo) {
            (Some(head), Some(base)) => !head.full_name.eq_ignore_ascii_case(&base.full_name),
            _ => true,
        };
        let author = response.user.map(|user| Author {
            bot: user.r#type == "Bot",
            login: user.login,
        });

        Ok(PullRequest {
            author,
            description: response.body.unwrap_or_default(),
            draft: response.draft,
            from_fork,
            head_sha,
            open: response.state == "open",
            title: response.title,
        })
    }

    async fn diff(&self, pull_request: &PullRequestRef) -> Result<Diff, GithubError> {
        const REQUEST: &str = "read the pull request's diff";
        let builder = self.client.get(self.url(pull_request, &[]));
        let response = self.send(REQUEST, builder, DIFF_MEDIA_TYPE).await?;
        // GitHub answers `406` when a diff is past what it renders.
        if response.status() == StatusCode::NOT_ACCEPTABLE {
            return Ok(Diff::TooLarge);
        }

        Ok(Diff::Text(
            text(REQUEST, successful(REQUEST, response).await?).await?,
        ))
    }

    async fn marked_review(
        &self,
        pull_request: &PullRequestRef,
        head: &HeadSha,
        reviewer: &str,
    ) -> Result<Option<PostedReview>, GithubError> {
        const REQUEST: &str = "list the pull request's reviews";
        let mut url = self.url(pull_request, &["reviews"]);
        for page in 1..=MAX_REVIEW_PAGES {
            url.query_pairs_mut()
                .clear()
                .append_pair("per_page", &REVIEW_PAGE_SIZE.to_string())
                .append_pair("page", &page.to_string());
            let reviews: Vec<ReviewResponse> =
                self.json(REQUEST, self.client.get(url.clone())).await?;
            let last = reviews.len() < REVIEW_PAGE_SIZE;
            if let Some(review) = reviews
                .into_iter()
                .find(|review| review.marks(head, reviewer))
            {
                return Ok(Some(PostedReview {
                    id: review.id,
                    url: review.html_url,
                }));
            }
            if last {
                break;
            }
        }

        Ok(None)
    }

    async fn post_review(
        &self,
        pull_request: &PullRequestRef,
        head: &HeadSha,
        body: &str,
        event: ReviewEvent,
    ) -> Result<PostedReview, GithubError> {
        let request = NewReview {
            body: render::with_head_marker(body, head),
            commit_id: head.as_str(),
            event,
        };
        let builder = self
            .client
            .post(self.url(pull_request, &["reviews"]))
            .json(&request);

        self.json("post the review", builder).await
    }
}

/// The parts of GitHub's pull request a program reads.
#[derive(Deserialize)]
struct PullRequestResponse {
    base: BranchResponse,
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    head: BranchResponse,
    state: String,
    title: String,
    user: Option<UserResponse>,
}

/// One end of a pull request.
#[derive(Deserialize)]
struct BranchResponse {
    /// The repository, `None` once it is deleted.
    repo: Option<RepositoryResponse>,
    #[serde(default)]
    sha: String,
}

#[derive(Deserialize)]
struct RepositoryResponse {
    full_name: String,
}

#[derive(Deserialize)]
struct UserResponse {
    login: String,
    r#type: String,
}

/// One review of a pull request.
#[derive(Deserialize)]
struct ReviewResponse {
    body: Option<String>,
    commit_id: Option<String>,
    html_url: String,
    id: u64,
    user: Option<UserResponse>,
}

impl ReviewResponse {
    /// Returns whether `reviewer` posted this review on `head` with the
    /// hidden marker of `head`.
    fn marks(&self, head: &HeadSha, reviewer: &str) -> bool {
        self.user
            .as_ref()
            .is_some_and(|user| user.login.eq_ignore_ascii_case(reviewer))
            && self
                .commit_id
                .as_deref()
                .is_some_and(|commit| commit.eq_ignore_ascii_case(head.as_str()))
            && self
                .body
                .as_deref()
                .is_some_and(|body| render::has_head_marker(body, head))
    }
}

/// The review a program posts.
#[derive(Serialize)]
struct NewReview<'head> {
    body: String,
    commit_id: &'head str,
    event: ReviewEvent,
}

/// Returns `response` when its status is a success, or the error its status
/// stands for.
async fn successful(request: &'static str, response: Response) -> Result<Response, GithubError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let retry_after = response
        .headers()
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let resets_at = window_reset(response.headers());
    // GitHub answers a rate limit with 429, or with 403 and either its
    // rate-limit headers or, for a secondary limit, only its message.
    let rate_limited = status == StatusCode::TOO_MANY_REQUESTS
        || (status == StatusCode::FORBIDDEN
            && (rate_limit_headers(response.headers())
                || response
                    .text()
                    .await
                    .is_ok_and(|message| message.to_ascii_lowercase().contains("rate limit"))));
    if rate_limited {
        return Err(GithubError::RateLimited {
            request,
            resets_at,
            retry_after,
            status: status.as_u16(),
        });
    }

    Err(GithubError::Refused {
        request,
        status: status.as_u16(),
    })
}

/// Returns whether the headers of a refused request say it hit a rate limit:
/// no requests remain in the window, or GitHub asks to wait.
fn rate_limit_headers(headers: &HeaderMap) -> bool {
    window_spent(headers) || headers.contains_key(RETRY_AFTER)
}

/// Returns whether no requests remain in GitHub's rate-limit window.
fn window_spent(headers: &HeaderMap) -> bool {
    headers
        .get("x-ratelimit-remaining")
        .is_some_and(|remaining| remaining.as_bytes() == b"0")
}

/// Returns when a spent rate-limit window resets, from its
/// `x-ratelimit-reset` in UTC epoch seconds.
fn window_reset(headers: &HeaderMap) -> Option<SystemTime> {
    if !window_spent(headers) {
        return None;
    }

    headers
        .get("x-ratelimit-reset")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)))
}

/// Returns the body of `response` as text.
async fn text(request: &'static str, response: Response) -> Result<String, GithubError> {
    response
        .text()
        .await
        .map_err(|source| GithubError::Unreachable {
            request,
            source: source.into(),
        })
}

#[cfg(test)]
#[path = "github_proxy_test.rs"]
mod proxy_tests;

#[cfg(test)]
#[path = "github_test.rs"]
mod tests;
