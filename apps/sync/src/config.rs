//! Startup configuration from command-line flags or their `SYNC_*`
//! environment variables, validated before the service starts.

use std::net::SocketAddr;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ag_router::{ModelError, OpenAiEmbeddings};
use ag_sync::planner::choice::{InvalidModelChoice, ModelChoice};
use ag_sync::planner::model::{Limits, ReasoningEffort};
use ag_sync::{BoxError, InvalidBaseUrl, checked_base_url};
use ag_sync_types::repository;
use clap::{Args, Parser, Subcommand};
use thiserror::Error;

use crate::serve::{ApiKey, DatabaseUrl, EmbeddingChoice, PlannerSettings, Settings, StoreChoice};

/// The base URL of `OpenAI`'s own API, which an `openai` embedding model
/// calls unless `SYNC_EMBEDDING_BASE_URL` names another.
const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";

/// The seconds without activity after which a claimed task reads as stale,
/// unless `--stale-after` says otherwise.
pub(crate) const DEFAULT_STALE_AFTER_SECONDS: u64 = 14_400;

/// The command line. Every flag has an environment variable of the same
/// name, and a flag overrides its variable.
#[derive(Parser)]
#[command(
    name = "sync-server",
    version,
    about = "Self-hosted record of the work happening in a project, served to agents over MCP"
)]
pub(crate) struct Cli {
    /// What to do.
    #[command(subcommand)]
    pub(crate) command: Command,
}

/// What `sync-server` does.
#[derive(Subcommand)]
pub(crate) enum Command {
    /// Serves the MCP endpoint until a stop signal arrives.
    Serve(Box<Serve>),
    /// Manages the files of the local embedding model.
    Model {
        /// What to do with them.
        #[command(subcommand)]
        command: ModelCommand,
    },
    /// Manages the members who may use this service.
    Member {
        /// Where the members are kept.
        #[command(flatten)]
        storage: Storage,
        /// What to do with them.
        #[command(subcommand)]
        command: MemberCommand,
    },
    /// Manages the access tokens of the members.
    Token {
        /// Where the tokens are kept.
        #[command(flatten)]
        storage: Storage,
        /// What to do with them.
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Manages the projects, their repositories, and their members.
    Project {
        /// Where the projects are kept.
        #[command(flatten)]
        storage: Storage,
        /// How to print the answer.
        #[command(flatten)]
        output: Output,
        /// What to do with them.
        #[command(subcommand)]
        command: ProjectCommand,
    },
    /// Lists the ideas of a project and decides on their proposals as the
    /// project's owner.
    Idea {
        /// Where the ideas are kept.
        #[command(flatten)]
        storage: Storage,
        /// How to print the answer.
        #[command(flatten)]
        output: Output,
        /// What to do with them.
        #[command(subcommand)]
        command: IdeaCommand,
    },
    /// Manages the standing decisions and the rules of a project as its owner.
    Decision {
        /// Where the decisions are kept.
        #[command(flatten)]
        storage: Storage,
        /// How to print the answer.
        #[command(flatten)]
        output: Output,
        /// What to do with them.
        #[command(subcommand)]
        command: DecisionCommand,
    },
    /// Manages the review schedules of a project as its owner.
    Review {
        /// Where the schedules are kept.
        #[command(flatten)]
        storage: Storage,
        /// How to print the answer.
        #[command(flatten)]
        output: Output,
        /// What to do with them.
        #[command(subcommand)]
        command: ReviewCommand,
    },
}

/// How a command that reads or changes a project prints its answer.
#[derive(Args)]
pub(crate) struct Output {
    /// Prints the answer as JSON, one document, instead of tab-separated
    /// lines.
    #[arg(long, global = true)]
    pub(crate) json: bool,
}

/// What `sync-server project` does. A project is named by its key and acted on
/// as its owner, a member of the roster, so no command takes the owner
/// again after `create`.
#[derive(Subcommand)]
pub(crate) enum ProjectCommand {
    /// Creates a project for a member, who becomes its owner, with the
    /// onboarding milestone and tasks every project starts with.
    Create {
        /// The project's key: 1 to 63 characters of `a-z`, `0-9`, `.`, `_`,
        /// and `-`, starting with a letter or digit, and held by no other
        /// project.
        key: String,
        /// The label people see.
        #[arg(long, value_name = "NAME")]
        name: String,
        /// The login of the member who owns the project.
        #[arg(long, value_name = "LOGIN")]
        owner: String,
        /// A repository the project's work is done in, as `owner/name`; give
        /// the flag again for each further one.
        #[arg(long = "repository", value_name = "REPOSITORY")]
        repositories: Vec<String>,
    },
    /// Lists the projects of every member of the roster, ordered by key.
    List,
    /// Shows a project: its owner, repositories, and members.
    Show {
        /// The project's key.
        key: String,
    },
    /// Changes the repositories the project lists, as its owner.
    Repositories {
        /// The project's key.
        key: String,
        /// A repository to list, as `owner/name`; give the flag again for
        /// each further one.
        #[arg(long = "add", value_name = "REPOSITORY")]
        add: Vec<String>,
        /// A repository to stop listing, as `owner/name`; give the flag
        /// again for each further one.
        #[arg(long = "remove", value_name = "REPOSITORY")]
        remove: Vec<String>,
    },
    /// Says whether agents may decide questions of their tasks that do not
    /// need a person, as the project's owner.
    AgentsDecide {
        /// The project's key.
        key: String,
        /// `on`, the default of every project, or `off`.
        #[arg(value_name = "on|off", action = clap::ArgAction::Set, value_parser = switch)]
        on: bool,
    },
    /// Manages who belongs to a project.
    Member {
        /// What to do with its members.
        #[command(subcommand)]
        command: ProjectMemberCommand,
    },
}

/// Returns whether `value` is `on`.
///
/// # Errors
///
/// Returns what the values are for any but `on` and `off`.
fn switch(value: &str) -> Result<bool, String> {
    match value {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("must be on or off".to_owned()),
    }
}

/// What `sync-server project member` does. A member of the roster joins at
/// once: no invitation waits for it to accept.
#[derive(Subcommand)]
pub(crate) enum ProjectMemberCommand {
    /// Adds a member of the roster to the project.
    Add {
        /// The project's key.
        key: String,
        /// The login of the member to add.
        login: String,
    },
    /// Lists the members of the project, its owner first.
    List {
        /// The project's key.
        key: String,
    },
    /// Removes a member from the project, which lets the roster remove it,
    /// unless it owns the project.
    Remove {
        /// The project's key.
        key: String,
        /// The login of the member to remove.
        login: String,
    },
}

/// What `sync-server idea` does. An idea is named by its project's key and its
/// own identifier, which starts with `idea_`.
#[derive(Subcommand)]
pub(crate) enum IdeaCommand {
    /// Lists the latest ideas of a project, the latest submitted first.
    List {
        /// The project's key.
        project: String,
    },
    /// Shows an idea with the proposal that waits for the owner.
    Show {
        /// The project's key.
        project: String,
        /// The idea's identifier.
        id: String,
    },
    /// Accepts the proposal of a `proposed` idea, which creates its
    /// milestone and tasks. The proposal is checked against the project as
    /// it is now, as the service checks one, and refused with the first rule
    /// it breaks.
    Accept {
        /// The project's key.
        project: String,
        /// The idea's identifier.
        id: String,
    },
    /// Turns the proposal of a `proposed` idea down; nothing is created.
    Reject {
        /// The project's key.
        project: String,
        /// The idea's identifier.
        id: String,
        /// Why, one line, recorded with the idea.
        #[arg(long, value_name = "REASON", default_value = "")]
        reason: String,
    },
}

/// What `sync-server decision` does. A standing decision answers one topic for
/// every question of a project that asks about it, so an agent does not wait
/// for a person to answer again. A rule guides agents and answers nothing.
#[derive(Subcommand)]
pub(crate) enum DecisionCommand {
    /// Lists the standing decisions of a project, ordered by topic.
    List {
        /// The project's key.
        project: String,
    },
    /// Lists the latest decisions of people and agents that still stand, each
    /// with the `seq` that `rule approve --source` takes.
    Recorded {
        /// The project's key.
        project: String,
    },
    /// Sets the decision of a topic, replacing the one it had.
    Set {
        /// The project's key.
        project: String,
        /// The topic: `merge`, `takeover`, or `dependency_bump`. A person
        /// always answers every other topic.
        topic: String,
        /// The answer, Markdown.
        text: String,
    },
    /// Revokes the decision of a topic, so a person answers it again.
    Revoke {
        /// The project's key.
        project: String,
        /// The topic.
        topic: String,
    },
    /// Manages the rules, guidance for agents that the owner approved.
    Rule {
        /// What to do with them.
        #[command(subcommand)]
        command: RuleCommand,
    },
}

/// What `sync-server decision rule` does. A rule is named by its `seq`, which
/// `list` shows.
#[derive(Subcommand)]
pub(crate) enum RuleCommand {
    /// Approves a rule, which agents read as the owner's guidance.
    Approve {
        /// The project's key.
        project: String,
        /// The rule.
        #[command(flatten)]
        rule: ApprovedRule,
    },
    /// Lists the live rules of a project, the latest approved first.
    List {
        /// The project's key.
        project: String,
    },
    /// Approves a rule in place of a live one, which ends.
    Replace {
        /// The project's key.
        project: String,
        /// The `seq` of the live rule to replace.
        seq: u64,
        /// The new rule.
        #[command(flatten)]
        rule: ApprovedRule,
    },
    /// Revokes a live rule, so that agents read it no more.
    Revoke {
        /// The project's key.
        project: String,
        /// The `seq` of the live rule to revoke.
        seq: u64,
    },
}

/// A rule as the owner approves it.
#[derive(Args)]
pub(crate) struct ApprovedRule {
    /// The question the rule guides, one line.
    pub(crate) question: String,
    /// The guidance, Markdown of at most 300 characters.
    pub(crate) text: String,
    /// The `seq` of the decision the rule is made from, which `decision
    /// recorded` shows. A decision about a topic that a person always answers
    /// makes no rule.
    #[arg(long, value_name = "SEQ")]
    pub(crate) source: Option<u64>,
}

/// What `sync-server review` does. A review schedule says how often a lens of
/// the project's health is reviewed and in which milestone the review tasks
/// are filed.
#[derive(Subcommand)]
pub(crate) enum ReviewCommand {
    /// Lists the review schedules of a project, ordered by lens.
    List {
        /// The project's key.
        project: String,
    },
    /// Sets or edits the schedule of a lens. A field left out keeps the
    /// schedule's value, or the lens's preset for a lens with no schedule
    /// yet, which also needs `--milestone`.
    Set {
        /// The project's key.
        project: String,
        /// The lens: `board`, `security`, `structure`, `docs`, `design`, or
        /// `delivery`.
        lens: String,
        /// Whether Sync files reviews of the lens.
        #[arg(long, value_name = "BOOL")]
        enabled: Option<bool>,
        /// Days between reviews, 1 to 180.
        #[arg(long, value_name = "DAYS")]
        every_days: Option<u64>,
        /// The number of the open milestone that holds the review tasks.
        #[arg(long, value_name = "NUMBER")]
        milestone: Option<u64>,
        /// Whether a large change of dependencies makes a review due.
        #[arg(long, value_name = "BOOL")]
        on_dependency_change: Option<bool>,
        /// What the review reads and looks for, at most 1000 characters.
        #[arg(long, value_name = "TEXT")]
        scope: Option<String>,
        /// How many whole hours a review may take, 1 to 40.
        #[arg(long, value_name = "HOURS")]
        time_box_hours: Option<u64>,
    },
    /// Removes the schedule of a lens.
    Remove {
        /// The project's key.
        project: String,
        /// The lens.
        lens: String,
    },
    /// Adds the agreed schedule of every lens the project has none of, which
    /// reviews board health daily, security every two weeks, structure and
    /// documents monthly, and design and delivery quarterly.
    Preset {
        /// The project's key.
        project: String,
        /// The number of the open milestone that holds the review tasks.
        #[arg(long, value_name = "NUMBER")]
        milestone: u64,
    },
}

/// What `sync-server member` does. A member has a login, which names it to the
/// other commands, and an identifier the store issues.
#[derive(Subcommand)]
pub(crate) enum MemberCommand {
    /// Adds a member. Its login is 1 to 100 ASCII letters, digits, hyphens,
    /// underscores, or dots, and no other member holds it in any letter case.
    Add {
        /// The new member's login.
        login: String,
    },
    /// Lists the members, the earliest added first.
    List,
    /// Removes a member and revokes every token it holds, unless it belongs
    /// to a project.
    Remove {
        /// The login of the member to remove.
        login: String,
    },
}

/// What `sync-server token` does. A token is what a member's agent sends as its
/// bearer credential; it maps to exactly one member.
#[derive(Subcommand)]
pub(crate) enum TokenCommand {
    /// Creates a token for a member and prints it on standard output. It is
    /// shown only now: the store keeps its hash alone.
    Create {
        /// The login of the member the token acts for.
        login: String,
        /// What the token is called, to tell it from the member's others.
        #[arg(long, value_name = "NAME", default_value = "token")]
        name: String,
    },
    /// Lists a member's live tokens, newest first, without their secrets.
    List {
        /// The login of the member.
        login: String,
    },
    /// Revokes a token of a member, which stops working at once.
    Revoke {
        /// The login of the member.
        login: String,
        /// The identifier `token list` shows, which starts with `tok_`.
        id: String,
    },
}

/// What `sync-server model` does.
#[derive(Subcommand)]
pub(crate) enum ModelCommand {
    /// Downloads the local embedding model's files over HTTPS into the model
    /// directory and checks their checksums. A file that is already there
    /// and checks out is kept.
    Fetch(Fetch),
}

/// Where the local embedding model's files are.
#[derive(Args)]
pub(crate) struct ModelFiles {
    /// Directory that holds the local embedding model's files, the ONNX
    /// model and its tokenizer.
    #[arg(
        long = "model-dir",
        env = "SYNC_MODEL_DIR",
        value_name = "DIRECTORY",
        default_value = "models"
    )]
    pub(crate) directory: PathBuf,
}

/// Settings of `sync-server model fetch`.
#[derive(Args)]
pub(crate) struct Fetch {
    /// Where the model's files go.
    #[command(flatten)]
    pub(crate) files: ModelFiles,
    /// Where the files come from, a mirror of the model repository's layout
    /// instead of Hugging Face. It must be an `https` URL; `http` is
    /// accepted for a loopback address only. The checksums are checked
    /// whatever the source. A value that is refused is never quoted.
    #[arg(
        long,
        env = "SYNC_MODEL_SOURCE",
        value_name = "URL",
        default_value = "https://huggingface.co",
        hide_env_values = true
    )]
    pub(crate) source: String,
}

/// The persistent stores, of which a command that keeps anything names one.
#[derive(Args)]
pub(crate) struct Storage {
    /// Postgres URL of the database Sync keeps everything in. It holds the
    /// database's password: prefer the environment variable, because a flag
    /// is visible to every process on the host. It is never logged or
    /// printed; one that does not parse fails at startup without being
    /// named.
    #[arg(
        long,
        env = "SYNC_DATABASE_URL",
        value_name = "URL",
        hide_env_values = true,
        global = true
    )]
    pub(crate) database_url: Option<String>,
    /// `SQLite` file Sync keeps everything in, created with its directory
    /// when it is missing.
    #[arg(long, env = "SYNC_SQLITE", value_name = "FILE", global = true)]
    pub(crate) sqlite: Option<PathBuf>,
}

impl Storage {
    /// Returns the persistent store the settings name, for a command that
    /// has nothing to do with a store that forgets.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidStore::Unnamed`] when none is set and
    /// [`InvalidStore::Several`] when both are.
    pub(crate) fn persistent(&self) -> Result<StoreChoice, InvalidStore> {
        match (&self.database_url, &self.sqlite) {
            (Some(url), None) => Ok(StoreChoice::Postgres(DatabaseUrl::new(url.clone()))),
            (None, Some(file)) => Ok(StoreChoice::Sqlite(file.clone())),
            (None, None) => Err(InvalidStore::Unnamed),
            (Some(_), Some(_)) => Err(InvalidStore::Several),
        }
    }
}

/// Settings of `sync-server serve`. Exactly one of the three stores is chosen.
#[derive(Args)]
pub(crate) struct Serve {
    /// Address to listen on.
    #[arg(
        long,
        env = "SYNC_LISTEN",
        value_name = "ADDRESS",
        default_value = "127.0.0.1:8788"
    )]
    pub(crate) listen: SocketAddr,
    /// Where Sync keeps everything.
    #[command(flatten)]
    pub(crate) storage: Storage,
    /// Keeps everything in this process's memory instead, lost when it
    /// stops: for trying Sync out only. Without a store, the service refuses
    /// to start, so that a deployment that lost its database setting cannot
    /// serve an empty record.
    #[arg(long, env = "SYNC_IN_MEMORY")]
    pub(crate) in_memory: bool,
    /// Seconds without activity after which a claimed task reads as stale.
    #[arg(
        long = "stale-after",
        env = "SYNC_STALE_AFTER",
        value_name = "SECONDS",
        default_value_t = DEFAULT_STALE_AFTER_SECONDS,
        value_parser = clap::value_parser!(u64).range(1..=31_536_000)
    )]
    pub(crate) stale_after_seconds: u64,
    /// Lets agents create projects for the member whose token they hold,
    /// through the `create_project` tool and within its limits. Off by
    /// default, because a project cannot be deleted. `sync-server project
    /// create` works either way and has no such limit.
    #[arg(long, env = "SYNC_AGENTS_CREATE_PROJECTS")]
    pub(crate) agents_create_projects: bool,
    /// The model that embeds tasks for search: `local` runs the model that
    /// `sync-server model fetch` downloads, in this process and without a key;
    /// `openai/<model>` or `openai-compatible/<model>` embeds through a
    /// remote API; `fake` embeds with a deterministic stand-in for tests;
    /// `off` embeds nothing, so a search ranks by words alone. An empty
    /// value is refused.
    #[arg(
        long,
        env = "SYNC_EMBEDDING_MODEL",
        value_name = "MODEL",
        default_value = "local"
    )]
    pub(crate) embedding_model: String,
    /// The key of a remote embedding model's API. It is a secret: prefer the
    /// environment variable, as for the database URL. It is never logged or
    /// printed, even when it is invalid.
    #[arg(
        long,
        env = "SYNC_EMBEDDING_API_KEY",
        value_name = "KEY",
        hide_env_values = true
    )]
    pub(crate) embedding_api_key: Option<String>,
    /// The remote embedding API's base URL, instead of `OpenAI`'s own: an
    /// `https` URL, or an `http` one when no key is set or the address is
    /// loopback, without credentials, query, or fragment. A value that is
    /// refused is never quoted.
    #[arg(
        long = "embedding-base-url",
        env = "SYNC_EMBEDDING_BASE_URL",
        value_name = "URL",
        hide_env_values = true
    )]
    pub(crate) embedding_base_url: Option<String>,
    /// The numbers in a vector of a remote embedding model.
    #[arg(
        long = "embedding-dimensions",
        env = "SYNC_EMBEDDING_DIMENSIONS",
        value_name = "NUMBERS"
    )]
    pub(crate) embedding_dimensions: Option<NonZeroU32>,
    /// The tokens a text of a remote embedding model may hold.
    #[arg(
        long = "embedding-max-input-tokens",
        env = "SYNC_EMBEDDING_MAX_INPUT_TOKENS",
        value_name = "TOKENS"
    )]
    pub(crate) embedding_max_input_tokens: Option<NonZeroU32>,
    /// The model that plans submitted ideas, as `provider/model` of a
    /// provider that takes an API key: anthropic, deepseek, gemini, kimi,
    /// minimax, muse, openai, openai-compatible, qwen, tencent, or zai. The
    /// planner is off without it and without its key, and the server then lists
    /// no idea tool and refuses ideas. An idea's text and the project's tasks
    /// go to this model's provider. An empty value is refused.
    #[arg(
        long = "planner-model",
        env = "SYNC_PLANNER_MODEL",
        value_name = "MODEL"
    )]
    pub(crate) planner_model: Option<String>,
    /// The key of the planner model's API. Every provider but
    /// `openai-compatible` needs it; a local server of that provider needs
    /// none, and an empty value is refused. It is a secret: prefer the
    /// environment variable, as for the database URL. It is never logged or
    /// printed, even when it is invalid.
    #[arg(
        long = "planner-api-key",
        env = "SYNC_PLANNER_API_KEY",
        value_name = "KEY",
        hide_env_values = true
    )]
    pub(crate) planner_api_key: Option<String>,
    /// The planner API's base URL, instead of the provider's own: an `https`
    /// URL, or an `http` one for a loopback address (for any address when no
    /// key is set), without credentials, query, or fragment. Only `qwen`
    /// needs it, since it has no endpoint of its own; `openai-compatible`
    /// defaults to Ollama's `http://127.0.0.1:11434/v1`. A value that is
    /// refused is never quoted.
    #[arg(
        long = "planner-base-url",
        env = "SYNC_PLANNER_BASE_URL",
        value_name = "URL",
        hide_env_values = true
    )]
    pub(crate) planner_base_url: Option<String>,
    /// The reasoning depth the planner asks its model for on every request:
    /// `low`, `medium`, `high`, `xhigh`, or `max`. Without it the model uses
    /// its own default. A model that the catalog says takes none refuses it
    /// at start, and an unknown value is a usage error.
    #[arg(
        long = "planner-effort",
        env = "SYNC_PLANNER_EFFORT",
        value_name = "EFFORT",
        value_parser = parse_effort
    )]
    pub(crate) planner_effort: Option<ReasoningEffort>,
    /// The most one attempt of a planning run may cost, in millionths of a
    /// US dollar at the model's list prices; an idea whose run fails for a
    /// reason that may pass is tried up to three times. A model with no list
    /// price runs under the other limits alone. An idea whose run reaches a
    /// limit fails.
    #[arg(
        long = "planner-cost-limit",
        env = "SYNC_PLANNER_COST_LIMIT",
        value_name = "MICRO_USD",
        default_value = "500000",
        value_parser = clap::value_parser!(u64).range(1..)
    )]
    pub(crate) planner_cost_limit: u64,
    /// The most requests to the model that one planning run may make.
    #[arg(
        long = "planner-max-turns",
        env = "SYNC_PLANNER_MAX_TURNS",
        value_name = "REQUESTS",
        default_value = "24"
    )]
    pub(crate) planner_max_turns: NonZeroU32,
    /// The tokens of context one planning run keeps its conversation within;
    /// the model must hold at least as many. Its answer, a reasoning model's
    /// thinking included, may use 8192 of them.
    #[arg(
        long = "planner-context-tokens",
        env = "SYNC_PLANNER_CONTEXT_TOKENS",
        value_name = "TOKENS",
        default_value = "128000",
        value_parser = clap::value_parser!(u64).range(16_000..=2_000_000)
    )]
    pub(crate) planner_context_tokens: u64,
    /// Seconds one planning run may take.
    #[arg(
        long = "planner-time-limit",
        env = "SYNC_PLANNER_TIME_LIMIT",
        value_name = "SECONDS",
        default_value = "300",
        value_parser = clap::value_parser!(u64).range(1..=3_600)
    )]
    pub(crate) planner_time_limit_seconds: u64,
    /// The checkouts the planner may read, each as `owner/name=directory`:
    /// the repository, spelled as a project lists it, and the directory of
    /// its working tree on this host. Give the flag again for each further
    /// one, or set the variable to the pairs separated by commas. A comma
    /// always separates pairs, so a directory name holds none, and an empty
    /// value is refused. The planner then reads the files of the
    /// repositories a project lists, and only those, and sends what it reads
    /// to the planner model's provider. Without it, the planner reads no
    /// repository. A directory that does not exist or cannot be read is
    /// refused at start.
    #[arg(
        long = "planner-checkout",
        env = "SYNC_PLANNER_CHECKOUTS",
        value_name = "REPOSITORY=DIRECTORY",
        value_delimiter = ','
    )]
    pub(crate) planner_checkouts: Vec<String>,
    /// Where the local embedding model's files are.
    #[command(flatten)]
    pub(crate) files: ModelFiles,
}

impl Serve {
    /// Returns what the service runs with.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidStore`] when no store or several are configured, and
    /// [`InvalidEmbedding`] for an embedding model that cannot be built.
    pub(crate) fn settings(&self) -> Result<Settings, BoxError> {
        Ok(Settings {
            agents_create_projects: self.agents_create_projects,
            embedding: self.embedding()?,
            listen: self.listen,
            planner: self.planner()?,
            stale_after_ms: self.stale_after_seconds * 1_000,
            store: self.store()?,
        })
    }

    /// Returns the planner to start, or none when neither its model nor its
    /// key is set.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidPlanner`] for a model of a provider that needs a key
    /// without one, a key without a model, an empty value, a model that is
    /// not `provider/model` of a provider that takes a key, or a base URL
    /// that is refused.
    fn planner(&self) -> Result<Option<PlannerSettings>, InvalidPlanner> {
        let model = match (
            self.planner_model.as_deref(),
            self.planner_api_key.as_deref(),
        ) {
            (None, None) if self.planner_checkouts.is_empty() => return Ok(None),
            (None, None) => return Err(InvalidPlanner::CheckoutsWithoutPlanner),
            (None, Some(_)) => return Err(InvalidPlanner::MissingModel),
            (Some(""), _) => return Err(InvalidPlanner::EmptyModel),
            (Some(model), _) => model,
        };
        let choice = model.parse::<ModelChoice>()?;
        let key = match self.planner_api_key.as_deref() {
            Some("") => return Err(InvalidPlanner::EmptyKey),
            Some(key) => Some(key),
            None if choice.requires_api_key() => return Err(InvalidPlanner::MissingKey),
            None => None,
        };
        let base_url = self
            .planner_base_url
            .as_deref()
            .map(|text| checked_base_url(text, key.is_some()))
            .transpose()
            .map_err(|fault| match fault {
                InvalidBaseUrl::Malformed => InvalidPlanner::BaseUrl,
                InvalidBaseUrl::CleartextKey => InvalidPlanner::CleartextKey,
            })?;

        let checkouts = self.checkouts()?;

        Ok(Some(PlannerSettings {
            api_key: key.map(|key| ApiKey::new(key.to_owned())),
            base_url: base_url.map(str::to_owned),
            checkouts,
            choice,
            effort: self.planner_effort,
            limits: Limits {
                context_tokens: NonZeroU64::new(self.planner_context_tokens)
                    .unwrap_or(NonZeroU64::MIN),
                cost_micro_usd: self.planner_cost_limit,
                max_model_turns: self.planner_max_turns,
                wall_time: Duration::from_secs(self.planner_time_limit_seconds),
            },
        }))
    }

    /// Returns the checkouts the planner may read, as the repository and the
    /// directory of each.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidPlanner`] for an entry that is not
    /// `owner/name=directory`, a repository listed twice in any letter case,
    /// and a directory that cannot be listed.
    fn checkouts(&self) -> Result<Vec<(String, PathBuf)>, InvalidPlanner> {
        let mut checkouts: Vec<(String, PathBuf)> = Vec::new();
        for entry in &self.planner_checkouts {
            let (name, directory) = entry
                .split_once('=')
                .filter(|(_, directory)| !directory.is_empty())
                .ok_or(InvalidPlanner::CheckoutEntry)?;
            let name =
                repository::check("repository", name).map_err(|_| InvalidPlanner::CheckoutEntry)?;
            if checkouts
                .iter()
                .any(|(listed, _)| repository::same(listed, &name))
            {
                return Err(InvalidPlanner::CheckoutRepeated(name));
            }
            if !Self::is_readable_directory(Path::new(directory)) {
                return Err(InvalidPlanner::CheckoutDirectory(name));
            }
            checkouts.push((name, PathBuf::from(directory)));
        }

        Ok(checkouts)
    }

    /// Returns whether `path` is a directory whose entries can be listed.
    fn is_readable_directory(path: &Path) -> bool {
        path.is_dir() && std::fs::read_dir(path).is_ok()
    }

    /// Returns the store to start with.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidStore`] when none or more than one is set.
    fn store(&self) -> Result<StoreChoice, InvalidStore> {
        match (self.storage.persistent(), self.in_memory) {
            (Ok(choice), false) => Ok(choice),
            (Err(InvalidStore::Unnamed), true) => Ok(StoreChoice::InMemory),
            (Err(InvalidStore::Unnamed), false) => Err(InvalidStore::Missing),
            _ => Err(InvalidStore::Several),
        }
    }

    /// Returns the model to embed tasks with.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidEmbedding`] for an empty model or key, a remote model
    /// without what it needs, or one its provider refuses.
    fn embedding(&self) -> Result<EmbeddingChoice, InvalidEmbedding> {
        let key = match self.embedding_api_key.as_deref() {
            Some("") => return Err(InvalidEmbedding::EmptyKey),
            key => key,
        };
        match self.embedding_model.as_str() {
            "" => Err(InvalidEmbedding::EmptyModel),
            "local" => Ok(EmbeddingChoice::Local(self.files.directory.clone())),
            "fake" => Ok(EmbeddingChoice::Fake),
            "off" => Ok(EmbeddingChoice::Off),
            model => match model.split_once('/') {
                Some(("openai", name)) => self.openai(name, key),
                Some(("openai-compatible", name)) => self.openai_compatible(name, key),
                _ => Err(InvalidEmbedding::Unknown),
            },
        }
    }

    /// Returns the base URL of the remote embedding API, when one is set.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidEmbedding::BaseUrl`] for a URL that is not an `http`
    /// or `https` URL with an authority and without credentials, query, or
    /// fragment, and [`InvalidEmbedding::CleartextKey`] for a key that
    /// would go over plain `http` to an address that is not loopback.
    fn base_url(&self, key: Option<&str>) -> Result<Option<&str>, InvalidEmbedding> {
        let Some(text) = self.embedding_base_url.as_deref() else {
            return Ok(None);
        };

        checked_base_url(text, key.is_some())
            .map(Some)
            .map_err(|fault| match fault {
                InvalidBaseUrl::Malformed => InvalidEmbedding::BaseUrl,
                InvalidBaseUrl::CleartextKey => InvalidEmbedding::CleartextKey,
            })
    }

    /// Returns the embedding model `name` that `OpenAI` lists, which needs the
    /// key.
    fn openai(&self, name: &str, key: Option<&str>) -> Result<EmbeddingChoice, InvalidEmbedding> {
        let key = key.ok_or(InvalidEmbedding::MissingKey)?;
        let base_url = self.base_url(Some(key))?.unwrap_or(OPENAI_BASE_URL);
        let provider = OpenAiEmbeddings::openai(base_url, key, name, self.embedding_dimensions)?;

        Ok(EmbeddingChoice::Provider(Arc::new(provider)))
    }

    /// Returns the embedding model `name` of the server at the base URL,
    /// whose vectors and texts have the sizes the configuration names.
    fn openai_compatible(
        &self,
        name: &str,
        key: Option<&str>,
    ) -> Result<EmbeddingChoice, InvalidEmbedding> {
        let base_url = self
            .base_url(key)?
            .ok_or(InvalidEmbedding::MissingBaseUrl)?;
        let dimensions = self
            .embedding_dimensions
            .ok_or(InvalidEmbedding::MissingDimensions)?;
        let max_input_tokens = self
            .embedding_max_input_tokens
            .ok_or(InvalidEmbedding::MissingMaxInputTokens)?;
        let provider = OpenAiEmbeddings::compatible(
            base_url,
            key.map(str::to_owned),
            name,
            dimensions,
            max_input_tokens,
        )?;

        Ok(EmbeddingChoice::Provider(Arc::new(provider)))
    }
}

/// Returns the reasoning effort `text` names.
fn parse_effort(text: &str) -> Result<ReasoningEffort, String> {
    ReasoningEffort::ALL
        .into_iter()
        .find(|effort| effort.as_str() == text)
        .ok_or_else(|| "expected low, medium, high, xhigh, or max".to_owned())
}

/// The planner settings do not name a planner that can be built. No reason
/// names the key, a URL, or anything else that was set.
#[derive(Debug, Eq, Error, PartialEq)]
pub(crate) enum InvalidPlanner {
    /// `SYNC_PLANNER_MODEL` names a provider that needs a key, and
    /// `SYNC_PLANNER_API_KEY` is not set.
    #[error(
        "SYNC_PLANNER_MODEL needs SYNC_PLANNER_API_KEY unless it is an openai-compatible model: \
         set it, or unset the model"
    )]
    MissingKey,
    /// `SYNC_PLANNER_API_KEY` is set without `SYNC_PLANNER_MODEL`.
    #[error("SYNC_PLANNER_API_KEY needs SYNC_PLANNER_MODEL: set it, or unset the key")]
    MissingModel,
    /// `SYNC_PLANNER_MODEL` is set but empty.
    #[error("SYNC_PLANNER_MODEL is empty: unset it, or set it to provider/model")]
    EmptyModel,
    /// `SYNC_PLANNER_API_KEY` is set but empty.
    #[error("SYNC_PLANNER_API_KEY is empty: unset it, or set it to the key of the planner API")]
    EmptyKey,
    /// `SYNC_PLANNER_MODEL` is not a model of a provider with a key.
    #[error("SYNC_PLANNER_MODEL is refused: {0}")]
    Model(#[from] InvalidModelChoice),
    /// `SYNC_PLANNER_BASE_URL` is not a base URL. It is never quoted.
    #[error(
        "SYNC_PLANNER_BASE_URL is not an http or https URL such as https://api.example.com/v1, \
         without credentials, query, or fragment"
    )]
    BaseUrl,
    /// The key would be sent over plain `http` beyond this machine.
    #[error(
        "SYNC_PLANNER_API_KEY would be sent over plain http: use an https base URL, or a loopback \
         address"
    )]
    CleartextKey,
    /// `SYNC_PLANNER_CHECKOUTS` is set without a planner to use it.
    #[error("SYNC_PLANNER_CHECKOUTS needs SYNC_PLANNER_MODEL: set it, or unset the checkouts")]
    CheckoutsWithoutPlanner,
    /// An entry of `SYNC_PLANNER_CHECKOUTS` is not `owner/name=directory`.
    /// It is never quoted.
    #[error(
        "SYNC_PLANNER_CHECKOUTS takes owner/name=directory entries, separated by commas: an entry \
         is not one"
    )]
    CheckoutEntry,
    /// `SYNC_PLANNER_CHECKOUTS` lists a repository more than once.
    #[error("SYNC_PLANNER_CHECKOUTS lists {0} more than once")]
    CheckoutRepeated(String),
    /// The directory `SYNC_PLANNER_CHECKOUTS` gives a repository does not
    /// exist or cannot be read. The directory and its contents are never
    /// quoted.
    #[error("SYNC_PLANNER_CHECKOUTS: the directory of {0} does not exist or cannot be read")]
    CheckoutDirectory(String),
}

/// The configuration names no store, or several.
#[derive(Debug, Eq, Error, PartialEq)]
pub(crate) enum InvalidStore {
    /// Neither a database nor a file is set, for a command that keeps
    /// something and so cannot use a store that forgets.
    #[error(
        "no store is configured: set SYNC_DATABASE_URL for the Postgres database, or SYNC_SQLITE \
         for the file, that the service keeps everything in"
    )]
    Unnamed,
    /// None of the three is set.
    #[error(
        "no store is configured: set SYNC_DATABASE_URL to keep everything in Postgres, \
         SYNC_SQLITE to keep it in a file, or SYNC_IN_MEMORY=true to keep it in memory for a \
         trial run"
    )]
    Missing,
    /// More than one is set.
    #[error(
        "more than one store is configured: set only one of SYNC_DATABASE_URL, SYNC_SQLITE, and \
         SYNC_IN_MEMORY"
    )]
    Several,
}

/// The embedding settings do not name a model that can be built. No reason
/// names the key, a URL, or anything else that was set.
#[derive(Debug, Eq, Error, PartialEq)]
pub(crate) enum InvalidEmbedding {
    /// `SYNC_EMBEDDING_MODEL` is set but empty.
    #[error(
        "SYNC_EMBEDDING_MODEL is empty: unset it for the local model, or set it to off, fake, \
         openai/<model>, or openai-compatible/<model>"
    )]
    EmptyModel,
    /// `SYNC_EMBEDDING_API_KEY` is set but empty.
    #[error("SYNC_EMBEDDING_API_KEY is empty: unset it, or set it to the key of the embedding API")]
    EmptyKey,
    /// The model is none of the values the setting takes.
    #[error(
        "SYNC_EMBEDDING_MODEL is not local, off, fake, openai/<model>, or \
         openai-compatible/<model>"
    )]
    Unknown,
    /// `SYNC_EMBEDDING_BASE_URL` is not a base URL. It is never quoted.
    #[error(
        "SYNC_EMBEDDING_BASE_URL is not an http or https URL such as https://api.example.com/v1, \
         without credentials, query, or fragment"
    )]
    BaseUrl,
    /// The key would be sent over plain `http` beyond this machine.
    #[error(
        "SYNC_EMBEDDING_API_KEY would be sent over plain http: use an https base URL, or a \
         loopback address"
    )]
    CleartextKey,
    /// An `openai` model needs `SYNC_EMBEDDING_API_KEY`.
    #[error("an openai embedding model needs SYNC_EMBEDDING_API_KEY")]
    MissingKey,
    /// An `openai-compatible` model needs `SYNC_EMBEDDING_BASE_URL`.
    #[error("an openai-compatible embedding model needs SYNC_EMBEDDING_BASE_URL")]
    MissingBaseUrl,
    /// An `openai-compatible` model needs `SYNC_EMBEDDING_DIMENSIONS`.
    #[error("an openai-compatible embedding model needs SYNC_EMBEDDING_DIMENSIONS")]
    MissingDimensions,
    /// An `openai-compatible` model needs `SYNC_EMBEDDING_MAX_INPUT_TOKENS`.
    #[error("an openai-compatible embedding model needs SYNC_EMBEDDING_MAX_INPUT_TOKENS")]
    MissingMaxInputTokens,
    /// The provider refused the model, with its reason, which quotes neither
    /// the base URL nor the key.
    #[error("the embedding model cannot be built: {0}")]
    Provider(String),
}

impl From<ModelError> for InvalidEmbedding {
    fn from(error: ModelError) -> Self {
        Self::Provider(error.to_string())
    }
}

#[cfg(test)]
#[path = "config_test.rs"]
mod tests;
