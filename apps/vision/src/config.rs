//! The command line: flags or their environment variables, validated into
//! [`Settings`] before anything is read or sent.
//!
//! Under GitHub Actions the job's own variables name the pull request, the
//! token, the API, and the step summary; `VISION_*` variables choose the
//! model and the limits. There is no default model, and a model setting
//! that is set only in part refuses to start, naming the setting to fix.
//!
//! An empty value counts as unset, since GitHub Actions passes an input left
//! unset as an empty string: a setting with a default takes it. The model's
//! key is required only once a pull request gets a review, because GitHub
//! gives a fork's or Dependabot's pull request no secrets, and those get no
//! review.

use std::ffi::OsStr;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use ag_vision::BoxError;
use ag_vision::agent::ReviewAgent;
use ag_vision::github::PullRequestRef;
use ag_vision::model::{InvalidModelChoice, ModelChoice};
use ag_vision::render::HeadSha;
use ag_vision::report::Notice;
use clap::builder::{FalseyValueParser, StringValueParser, TypedValueParser};
use clap::{ArgAction, Args, Parser, Subcommand};
use thiserror::Error;
use url::Url;

use crate::review::Limits;

/// The login GitHub Actions' token posts reviews as.
const ACTIONS_LOGIN: &str = "github-actions[bot]";
/// The event action reviewed when none is listed.
const DEFAULT_ACTION: &str = "opened";
/// GitHub's REST API.
const DEFAULT_API_URL: &str = "https://api.github.com";
/// The most one review may cost by default, in micro-USD.
const DEFAULT_COST_LIMIT: u64 = 250_000;
/// The model requests one review may make by default.
const DEFAULT_MAX_TURNS: u32 = 24;
/// The tokens of context one review keeps within by default.
const DEFAULT_CONTEXT_TOKENS: u64 = 128_000;
/// The largest diff reviewed by default, in bytes.
const DEFAULT_MAX_DIFF_BYTES: u64 = 1_048_576;
/// The seconds the model may take by default.
const DEFAULT_TIME_LIMIT: u64 = 540;
/// The label of the operator's notice at the top of every review.
const NOTICE_LABEL: &str = "Notice";

/// The command line. Every flag but the pull request's has an environment
/// variable, and a flag overrides its variable.
#[derive(Parser)]
#[command(
    name = "agentty-vision",
    version,
    about = "Agentty Vision: a one-shot, read-only review of a pull request by a model"
)]
pub(crate) struct Cli {
    /// What to do.
    #[command(subcommand)]
    pub(crate) command: Command,
}

/// What `agentty-vision` does.
#[derive(Subcommand)]
pub(crate) enum Command {
    /// Reviews one pull request and exits: 0 when the review was posted or
    /// the pull request gets none, 1 when the review failed, and 2 when the
    /// configuration or the event is invalid.
    Review(Box<Review>),
}

/// The flags of `agentty-vision review`.
#[derive(Args)]
pub(crate) struct Review {
    /// The `pull_request` event to review, as GitHub Actions writes it.
    /// Ignored when `--pull-request` names the pull request.
    #[arg(long = "event", env = "GITHUB_EVENT_PATH", value_name = "FILE")]
    pub(crate) event: Option<PathBuf>,
    /// The name of the event, which must be `pull_request`.
    #[arg(long = "event-name", env = "GITHUB_EVENT_NAME", value_name = "NAME")]
    pub(crate) event_name: Option<String>,
    /// The event actions to review, separated by commas, such as
    /// `opened,synchronize,ready_for_review`. Any other action exits without
    /// a review.
    #[arg(
        long = "actions",
        env = "VISION_ACTIONS",
        value_name = "ACTIONS",
        value_delimiter = ',',
        default_value = DEFAULT_ACTION
    )]
    pub(crate) actions: Vec<String>,
    /// The repository of the pull request to review, instead of an event.
    #[arg(
        long = "repository",
        value_name = "OWNER/NAME",
        requires = "pull_request"
    )]
    pub(crate) repository: Option<String>,
    /// The number of the pull request to review, instead of an event.
    #[arg(long = "pull-request", value_name = "NUMBER", requires = "repository")]
    pub(crate) pull_request: Option<NonZeroU64>,
    /// The checked-out head commit of the pull request, which the review
    /// reads and never runs.
    #[arg(long = "tree", env = "VISION_TREE", value_name = "DIRECTORY")]
    pub(crate) tree: Option<PathBuf>,
    /// The commit the tree holds. A pull request whose head moved past it
    /// gets no review. The event's head commit by default.
    #[arg(long = "head-sha", env = "VISION_HEAD_SHA", value_name = "SHA")]
    pub(crate) head_sha: Option<String>,
    /// The token that reads the pull request and posts the review. It is
    /// never logged or printed.
    #[arg(
        long = "github-token",
        env = "GITHUB_TOKEN",
        value_name = "TOKEN",
        hide_env_values = true
    )]
    pub(crate) github_token: Option<String>,
    /// GitHub's REST API, or a GitHub Enterprise Server's
    /// `https://<host>/api/v3`.
    #[arg(
        long = "github-api-url",
        env = "GITHUB_API_URL",
        value_name = "URL",
        default_value = DEFAULT_API_URL,
        value_parser = or_default(DEFAULT_API_URL.to_owned(), StringValueParser::new())
    )]
    pub(crate) github_api_url: String,
    /// The login the token posts as, by which a rerun finds the review it
    /// already posted on the head commit.
    #[arg(
        long = "reviewer",
        env = "VISION_REVIEWER",
        value_name = "LOGIN",
        default_value = ACTIONS_LOGIN,
        value_parser = or_default(ACTIONS_LOGIN.to_owned(), StringValueParser::new())
    )]
    pub(crate) reviewer: String,
    /// Posts the review as an approval instead of a comment. GitHub Actions'
    /// token may approve only where the repository lets Actions approve pull
    /// requests.
    #[arg(
        long = "approve",
        env = "VISION_APPROVE",
        action = ArgAction::SetTrue,
        value_parser = FalseyValueParser::new()
    )]
    pub(crate) approve: bool,
    /// Prints the review instead of posting it.
    #[arg(long = "dry-run", action = ArgAction::SetTrue)]
    pub(crate) dry_run: bool,
    /// The model that reviews, as `provider/model` of a provider that takes
    /// an API key: anthropic, deepseek, gemini, kimi, minimax, muse, openai,
    /// openai-compatible, qwen, tencent, or zai. There is no default. The
    /// pull request and the files the review reads go to this model's
    /// provider.
    #[arg(long = "model", env = "VISION_MODEL", value_name = "MODEL")]
    pub(crate) model: Option<String>,
    /// The key of the model's API. Every provider but `openai-compatible`
    /// needs it once a pull request gets a review. It is never logged or
    /// printed.
    #[arg(
        long = "api-key",
        env = "VISION_API_KEY",
        value_name = "KEY",
        hide_env_values = true
    )]
    pub(crate) api_key: Option<String>,
    /// The model API's base URL, instead of the provider's own: an `https`
    /// URL, or an `http` one for a loopback address when a key is set,
    /// without credentials, query, or fragment. `qwen` needs it. An empty
    /// value counts as unset.
    #[arg(
        long = "base-url",
        env = "VISION_BASE_URL",
        value_name = "URL",
        hide_env_values = true
    )]
    pub(crate) base_url: Option<String>,
    /// The most one review may cost, in millionths of a US dollar at the
    /// model's list prices. A model with no list price runs under the other
    /// limits alone.
    #[arg(
        long = "cost-limit",
        env = "VISION_COST_LIMIT",
        value_name = "MICRO_USD",
        default_value_t = DEFAULT_COST_LIMIT,
        value_parser = or_default(DEFAULT_COST_LIMIT, clap::value_parser!(u64).range(1..))
    )]
    pub(crate) cost_limit: u64,
    /// The most requests to the model one review may make.
    #[arg(
        long = "max-turns",
        env = "VISION_MAX_TURNS",
        value_name = "REQUESTS",
        default_value_t = DEFAULT_MAX_TURNS,
        value_parser = or_default(DEFAULT_MAX_TURNS, clap::value_parser!(u32).range(1..))
    )]
    pub(crate) max_turns: u32,
    /// The tokens of context one review keeps its conversation within; the
    /// model must hold at least as many.
    #[arg(
        long = "context-tokens",
        env = "VISION_CONTEXT_TOKENS",
        value_name = "TOKENS",
        default_value_t = DEFAULT_CONTEXT_TOKENS,
        value_parser = or_default(
            DEFAULT_CONTEXT_TOKENS,
            clap::value_parser!(u64).range(16_000..=2_000_000)
        )
    )]
    pub(crate) context_tokens: u64,
    /// The largest diff reviewed, in bytes; a larger pull request gets no
    /// review.
    #[arg(
        long = "max-diff-bytes",
        env = "VISION_MAX_DIFF_BYTES",
        value_name = "BYTES",
        default_value_t = DEFAULT_MAX_DIFF_BYTES,
        value_parser = or_default(DEFAULT_MAX_DIFF_BYTES, clap::value_parser!(u64).range(1..))
    )]
    pub(crate) max_diff_bytes: u64,
    /// Seconds the model may take for one review.
    #[arg(
        long = "time-limit",
        env = "VISION_TIME_LIMIT",
        value_name = "SECONDS",
        default_value_t = DEFAULT_TIME_LIMIT,
        value_parser = or_default(DEFAULT_TIME_LIMIT, clap::value_parser!(u64).range(1..=3_600))
    )]
    pub(crate) time_limit: u64,
    /// A sentence every review leads with, such as what the model's provider
    /// may do with what it reads. An empty value counts as unset.
    #[arg(long = "notice", env = "VISION_NOTICE", value_name = "TEXT")]
    pub(crate) notice: Option<String>,
    /// The file the outcome and the review's figures are appended to, as
    /// GitHub Actions' step summary.
    #[arg(
        long = "step-summary",
        env = "GITHUB_STEP_SUMMARY",
        value_name = "FILE"
    )]
    pub(crate) step_summary: Option<PathBuf>,
    /// Writes the outcome as a GitHub Actions annotation.
    #[arg(
        long = "annotate",
        env = "GITHUB_ACTIONS",
        action = ArgAction::SetTrue,
        value_parser = FalseyValueParser::new(),
        hide = true
    )]
    pub(crate) annotate: bool,
}

impl Review {
    /// Returns what the review runs with.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidSettings`] naming the setting to fix. No reason
    /// quotes the token, the key, or the base URL.
    pub(crate) fn settings(self) -> Result<Settings, InvalidSettings> {
        let model = self.model_settings()?;
        let source = self.source()?;
        let tree = self.tree.ok_or(InvalidSettings::MissingTree)?;
        if !tree.is_dir() {
            return Err(InvalidSettings::Tree);
        }
        let head = match self.head_sha.as_deref() {
            None | Some("") => None,
            Some(sha) => Some(HeadSha::parse(sha).ok_or(InvalidSettings::HeadSha)?),
        };
        let token = match self.github_token {
            None => return Err(InvalidSettings::MissingToken),
            Some(token) if token.is_empty() => return Err(InvalidSettings::MissingToken),
            Some(token) => token,
        };
        let mut actions: Vec<String> = self
            .actions
            .into_iter()
            .map(|action| action.trim().to_owned())
            .filter(|action| !action.is_empty())
            .collect();
        if actions.is_empty() {
            actions.push(DEFAULT_ACTION.to_owned());
        }

        Ok(Settings {
            actions,
            annotate: self.annotate,
            api_url: self.github_api_url,
            approve: self.approve,
            dry_run: self.dry_run,
            event_name: self.event_name.filter(|name| !name.is_empty()),
            head,
            limits: Limits {
                context_tokens: NonZeroU64::new(self.context_tokens).unwrap_or(NonZeroU64::MIN),
                cost_micro_usd: self.cost_limit,
                max_diff_bytes: self.max_diff_bytes,
                max_model_turns: NonZeroU32::new(self.max_turns).unwrap_or(NonZeroU32::MIN),
                wall_time: Duration::from_secs(self.time_limit),
            },
            model,
            notice: self
                .notice
                .filter(|notice| !notice.trim().is_empty())
                .map(|notice| Notice::new(NOTICE_LABEL, notice.trim())),
            reviewer: self.reviewer,
            source,
            step_summary: self.step_summary,
            token,
            tree,
        })
    }

    /// Returns the model to review with. Whether its key is set is checked
    /// only once a pull request gets a review, by [`ModelSettings::agent`].
    ///
    /// # Errors
    ///
    /// Returns [`InvalidSettings`] when the model is unset, empty, or not
    /// `provider/model`, when its provider needs a base URL that is not
    /// set, or when the base URL is refused.
    fn model_settings(&self) -> Result<ModelSettings, InvalidSettings> {
        let choice = match self.model.as_deref() {
            None => return Err(InvalidSettings::MissingModel),
            Some("") => return Err(InvalidSettings::EmptyModel),
            Some(model) => model.parse::<ModelChoice>()?,
        };
        let api_key = self.api_key.clone().filter(|key| !key.is_empty());
        let base_url = self
            .base_url
            .as_deref()
            .filter(|text| !text.is_empty())
            .map(|text| checked_base_url(text, api_key.is_some()))
            .transpose()?;
        if base_url.is_none() && !choice.has_default_base_url() {
            return Err(InvalidSettings::MissingBaseUrl);
        }

        Ok(ModelSettings {
            api_key,
            base_url,
            choice,
        })
    }

    /// Returns where the pull request comes from: the flags, or else the
    /// event file.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidSettings`] when neither names one, or the repository
    /// is not `owner/name`.
    fn source(&self) -> Result<Source, InvalidSettings> {
        if let (Some(repository), Some(number)) = (self.repository.as_deref(), self.pull_request) {
            let (owner, name) = repository
                .split_once('/')
                .filter(|(owner, name)| is_name(owner) && is_name(name))
                .ok_or(InvalidSettings::Repository)?;

            return Ok(Source::PullRequest(PullRequestRef {
                number: number.get(),
                owner: owner.to_owned(),
                repository: name.to_owned(),
            }));
        }

        match &self.event {
            Some(path) if !path.as_os_str().is_empty() => Ok(Source::Event(path.clone())),
            _ => Err(InvalidSettings::MissingPullRequest),
        }
    }
}

/// Parses a value with a parser, or gives a default for an empty one, as
/// GitHub Actions passes an input left unset.
#[derive(Clone)]
struct EmptyAsDefault<Inner: TypedValueParser>
where
    Inner::Value: Clone,
{
    default: Inner::Value,
    inner: Inner,
}

/// Returns a parser that parses with `inner`, or gives `default` for an
/// empty value.
fn or_default<Inner>(default: Inner::Value, inner: Inner) -> EmptyAsDefault<Inner>
where
    Inner: TypedValueParser,
    Inner::Value: Clone,
{
    EmptyAsDefault { default, inner }
}

impl<Inner> TypedValueParser for EmptyAsDefault<Inner>
where
    Inner: TypedValueParser,
    Inner::Value: Clone + Send + Sync + 'static,
{
    type Value = Inner::Value;

    fn parse_ref(
        &self,
        command: &clap::Command,
        argument: Option<&clap::Arg>,
        value: &OsStr,
    ) -> Result<Self::Value, clap::Error> {
        if value.is_empty() {
            return Ok(self.default.clone());
        }

        self.inner.parse_ref(command, argument, value)
    }
}

/// What a review runs with.
pub(crate) struct Settings {
    /// The event actions to review.
    pub(crate) actions: Vec<String>,
    /// Whether to write the outcome as a GitHub Actions annotation.
    pub(crate) annotate: bool,
    /// GitHub's REST API.
    pub(crate) api_url: String,
    /// Whether to approve instead of comment.
    pub(crate) approve: bool,
    /// Whether to print the review instead of posting it.
    pub(crate) dry_run: bool,
    /// The name of the event the job runs on, when it is known.
    pub(crate) event_name: Option<String>,
    /// The commit the tree holds, when the flags name it.
    pub(crate) head: Option<HeadSha>,
    /// What one review may use.
    pub(crate) limits: Limits,
    /// The model to review with.
    pub(crate) model: ModelSettings,
    /// The sentence every review leads with, if any.
    pub(crate) notice: Option<Notice>,
    /// The login the token posts as.
    pub(crate) reviewer: String,
    /// Where the pull request comes from.
    pub(crate) source: Source,
    /// The step summary file, if any.
    pub(crate) step_summary: Option<PathBuf>,
    /// GitHub's token. It is never logged or printed.
    pub(crate) token: String,
    /// The checked-out head commit.
    pub(crate) tree: PathBuf,
}

/// The model a review runs on.
pub(crate) struct ModelSettings {
    /// The key of its API, if its provider takes one. It is never logged or
    /// printed.
    pub(crate) api_key: Option<String>,
    /// Its API's base URL, instead of the provider's own.
    pub(crate) base_url: Option<String>,
    /// The provider and the model.
    pub(crate) choice: ModelChoice,
}

impl ModelSettings {
    /// Returns the agent that reviews.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidSettings::MissingKey`] when the provider needs a key
    /// that is not set, or the error of a client or catalog that cannot be
    /// built, which never holds the key.
    pub(crate) fn agent(&self) -> Result<ReviewAgent, BoxError> {
        if self.api_key.is_none() && self.choice.requires_api_key() {
            return Err(InvalidSettings::MissingKey.into());
        }

        self.choice
            .agent(self.api_key.as_deref(), self.base_url.as_deref())
    }
}

/// Where the pull request to review comes from.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Source {
    /// The flags name it.
    PullRequest(PullRequestRef),
    /// GitHub Actions' event file names it.
    Event(PathBuf),
}

/// The settings cannot start a review. No reason quotes a token, a key, or
/// a URL.
#[derive(Debug, Eq, Error, PartialEq)]
pub(crate) enum InvalidSettings {
    /// No model is set, and there is no default.
    #[error("VISION_MODEL is not set: set it to the provider/model that reviews")]
    MissingModel,
    /// The model is set but empty.
    #[error("VISION_MODEL is empty: set it to the provider/model that reviews")]
    EmptyModel,
    /// The model is not `provider/model` of a provider with a key.
    #[error("VISION_MODEL is refused: {0}")]
    Model(#[from] InvalidModelChoice),
    /// The model's provider needs a key that is not set or is empty.
    #[error(
        "VISION_MODEL needs VISION_API_KEY unless it is an openai-compatible model: set the key"
    )]
    MissingKey,
    /// The model's provider has no endpoint of its own.
    #[error("VISION_MODEL's provider has no endpoint of its own: set VISION_BASE_URL")]
    MissingBaseUrl,
    /// The base URL is not one. It is never quoted.
    #[error(
        "VISION_BASE_URL is not an http or https URL such as https://api.example.com/v1, without \
         credentials, query, or fragment"
    )]
    BaseUrl,
    /// The key would go over plain `http` beyond this machine.
    #[error(
        "VISION_API_KEY would be sent over plain http: use an https VISION_BASE_URL, or a \
         loopback address"
    )]
    CleartextKey,
    /// Neither the flags nor an event file name the pull request.
    #[error(
        "no pull request is named: set GITHUB_EVENT_PATH to a pull_request event, or pass \
         --repository and --pull-request"
    )]
    MissingPullRequest,
    /// `--repository` is not `owner/name`.
    #[error("--repository is not owner/name")]
    Repository,
    /// No tree is set.
    #[error("VISION_TREE is not set: set it to the checked-out head commit of the pull request")]
    MissingTree,
    /// The tree is not a directory.
    #[error("VISION_TREE is not a directory: set it to the checked-out head commit")]
    Tree,
    /// The head commit is not a commit hash.
    #[error("VISION_HEAD_SHA is not a commit hash: set it to the commit the tree holds")]
    HeadSha,
    /// No token is set.
    #[error("GITHUB_TOKEN is not set: set it to a token that reads and reviews pull requests")]
    MissingToken,
}

/// Returns whether `text` is a repository owner's or name's form: letters,
/// digits, `-`, `_`, and `.`, not `.` or `..`.
fn is_name(text: &str) -> bool {
    !text.is_empty()
        && text != "."
        && text != ".."
        && text
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character))
}

/// Returns `text` without a trailing slash when it is a base URL: an `http`
/// or `https` URL with a host and without credentials, query, or fragment,
/// and, when a key goes with it, not plain `http` beyond loopback.
fn checked_base_url(text: &str, has_key: bool) -> Result<String, InvalidSettings> {
    let url = Url::from_str(text).map_err(|_| InvalidSettings::BaseUrl)?;
    let host = url.host_str().ok_or(InvalidSettings::BaseUrl)?;
    let valid = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none();
    if !valid {
        return Err(InvalidSettings::BaseUrl);
    }
    if url.scheme() == "http" && has_key && !is_loopback(host) {
        return Err(InvalidSettings::CleartextKey);
    }

    Ok(text.trim_end_matches('/').to_owned())
}

/// Returns whether `host` names this machine.
fn is_loopback(host: &str) -> bool {
    host == "localhost"
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
#[path = "config_test.rs"]
mod tests;
