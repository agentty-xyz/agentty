//! Host configuration, provider credentials, and per-turn harness assembly.

use std::collections::{BTreeMap, HashMap};
use std::ffi::{OsStr, OsString};
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use std::{env, io};

use ag_contracts::{
    CommandScope, HostCacheSharing, PermissionMode, ReasoningLevel, SessionCommandOutput,
    SessionCommandRequest, ToolEnvironment, TranscriptTurn,
};
use ag_harness::bash::{BashArguments, BashConfig};
use ag_harness::catalog::{
    Capabilities, ModelCatalog, ModelHandle, ModelId, ModelSelector, ModelSpec,
};
use ag_harness::lifecycle::{LifecycleObserver, LifecycleObserverSet, LifecycleTraceObserver};
use ag_harness::model::{
    ContextPolicy, ModelClient, ModelCompletion, ModelMetadata, ModelProfile, ModelRegistry,
    ModelRequest, ReasoningEffort,
};
use ag_harness::provider::{
    ChatGptConfig, CostTier, EXCHANGE_DIRECTORY_ENV, LocalServerKind, ModelConfiguration,
    ModelConfigurationError, ModelProvider, OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV, RunningModel,
    agentty_data_dir, chatgpt_shared_auth_file,
};
use ag_harness::sandbox::{Sandbox, run_command};
use ag_harness::store::SqliteStore;
use ag_harness::{
    ApprovalHandler, ComparisonBase, Delegation, Harness, HarnessError, InstructionFiles, Model,
    ModelError, OutputSchema, Repository, RepositoryError, RunRequest, SessionError, ToolSet,
    TurnInput, TurnRange,
};
use ag_protocol::{
    ProtocolRequestProfile, SchemaRequiredPolicy, SessionTurnKind, bounded_protocol_output_schema,
    bounded_turn_output_schema,
};
use ag_session::{
    AgentKind, AgentModel, ConfiguredContextWindow, HarnessModelOption, HarnessModelStatus,
    MINIMUM_RUNNING_CONTEXT_WINDOW, ModelCost, ServedModel,
};
use ag_telemetry::{Context, TraceContextExt as _};
use async_trait::async_trait;

use super::cargo_cache::TrustedCargoCache;
use super::cost_cap::HarnessCostCap;
use super::sandbox::{
    CommandSandbox, SESSION_SANDBOX, UTILITY_SANDBOX, command_output, sandbox_state,
};
use super::{exchange_recording, transcript};
use crate::agent::model_profile;

/// Revision of Agentty's harness model registrations. Durable sessions record
/// it and require the same value on resume.
///
/// Image input joined the declared capabilities without a new revision: the
/// harness weighs that capability only for image-bearing input, which
/// Agentty rejects before a harness turn, so recorded sessions and text
/// retries are unaffected while older sessions keep resuming.
const REGISTRATION_REVISION: &str = "agentty-native-2";
/// Conservative profile for a harness model without a declared profile. Its
/// default estimator runs up to 46% under dense content and further under
/// small requests whose fixed provider cost it never weighs.
const FALLBACK_MODEL_PROFILE: ModelProfile =
    ModelProfile::new(128_000).with_estimate_margin(16_384, 50);
/// Last context window and response limit each local server reported for a
/// model, by base URL and model, kept for the life of the process. A later
/// lookup that fails reuses it, so a slow or briefly unreachable models
/// listing does not shrink a turn back to the default window.
static REPORTED_MODELS: LazyLock<Mutex<HashMap<(String, String), RunningModel>>> =
    LazyLock::new(Mutex::default);
/// Placeholder endpoint for resume-only registrations, which never send
/// requests.
const RESUME_ONLY_BASE_URL: &str = "http://127.0.0.1";
/// Placeholder key for resume-only registrations, nonblank because a blank
/// required key counts as missing.
const RESUME_ONLY_API_KEY: &str = "resume-only";
/// SQLite file holding one session's durable harness history.
const SESSION_DATABASE_FILE: &str = "harness.db";
/// Trusted Bash executable used by edit-mode `bash` calls.
const BASH_EXECUTABLE: &str = "/bin/bash";
/// Nonsecret identity of the native sandbox Bash policy, for what the
/// recorded policy does not name itself. Change it when a granted variable
/// keeps its name but changes its value, when the Bash executable's
/// contents change, or when the `ag-harness` sandbox enforcement changes. A
/// new grant or variable name needs no new revision: the recorded policy
/// already lists it.
const BASH_POLICY_REVISION: &str = "agentty-native-sandbox-1";
/// Policy revision of sessions sharing the host's dependency caches, whose
/// cache variables name the host's caches instead of the temporary
/// directory's.
const HOST_CACHE_POLICY_REVISION: &str = "agentty-native-sandbox-1-host-caches";
/// Directory beside a session's harness database that its commands use as
/// `TMPDIR` and for tool caches.
const SESSION_TEMPORARY_DIRECTORY: &str = "tmp";
/// Directory under the data root holding one temporary directory per
/// running utility prompt. Agentty session ids never start with a dot.
const UTILITY_TEMPORARY_PARENT: &str = ".utility";
/// Deadline for one `bash` call.
const BASH_TIMEOUT: Duration = Duration::from_secs(600);
/// Deadline for one command a host runs in a session's sandbox, such as a
/// repository's commit hooks, which can build and test a whole project:
/// the longest deadline the harness accepts.
const SESSION_COMMAND_TIMEOUT: Duration = Duration::from_secs(3600);
/// Environment variable naming the model the OpenAI-compatible server serves
/// for [`AgentModel::OpenAiCompatible`], such as Ollama's `qwen3:latest`.
const OPENAI_COMPATIBLE_MODEL_ENV: &str = "OPENAI_COMPATIBLE_MODEL";
/// Command that stores the sign-in [`ModelProvider::ChatGpt`] needs.
const CHATGPT_SIGN_IN_COMMAND: &str = "ag-harness login chatgpt";
/// Name of the global instruction file in Agentty's data directory, which
/// harness sessions read before the repository's own `AGENTS.md`.
const INSTRUCTION_FILE: &str = "AGENTS.md";
/// Environment prefixes that carry provider keys, credential files, and
/// endpoints, withheld from `bash`. `OPENAI_` covers both `OpenAI` and
/// OpenAI-compatible variables, and `CLAUDE_CODE_OAUTH_TOKEN` the Claude
/// subscription token Claude Code reads beside the `ANTHROPIC_` variables.
const PROVIDER_ENVIRONMENT_PREFIXES: [&str; 12] = [
    "ANTHROPIC_",
    "CHATGPT_",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "DASHSCOPE_",
    "DEEPSEEK_",
    "GEMINI_",
    "KIMI_",
    "MINIMAX_",
    "MODEL_",
    "OPENAI_",
    "TOKENHUB_",
    "ZAI_",
];
/// Prefixes of variable names withheld from `bash` as credentials, matched
/// case-insensitively.
const CREDENTIAL_PREFIXES: [&str; 5] = ["AWS_", "GH_", "GITHUB_", "GITLAB_", "GLAB_"];
/// Endings of variable names withheld from `bash` as credentials, matched
/// case-insensitively: `*_KEY` (including `*_API_KEY`) and the connection
/// strings that embed passwords.
const CREDENTIAL_SUFFIXES: [&str; 3] = ["_KEY", "DATABASE_URL", "_DSN"];
/// Words whose presence anywhere in a variable name withholds it from
/// `bash` as a credential, matched case-insensitively, such as
/// `NPM_TOKEN` or `CARGO_REGISTRY_TOKEN`.
const CREDENTIAL_WORDS: [&str; 5] = ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "CREDENTIAL"];
/// Start and end of the OpenTelemetry exporter's header variables, withheld
/// from `bash` as credentials and matched case-insensitively:
/// `OTEL_EXPORTER_OTLP_HEADERS` and its per-signal forms such as
/// `OTEL_EXPORTER_OTLP_TRACES_HEADERS`, whose values usually carry an
/// access key. Other `OTEL_` variables are granted.
const OTLP_HEADER_AFFIXES: (&str, &str) = ("OTEL_EXPORTER_OTLP_", "HEADERS");
/// Variables granted to `bash` first, so the harness environment limit never
/// drops them.
const PRIORITY_ENVIRONMENT: [&str; 17] = [
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LC_ALL",
    "TERM",
    "TMPDIR",
    "SSH_AUTH_SOCK",
    "GIT_SSH_COMMAND",
    "CARGO_HOME",
    "RUSTUP_HOME",
    "RUSTUP_TOOLCHAIN",
    "VIRTUAL_ENV",
    "XDG_CONFIG_HOME",
    "XDG_CACHE_HOME",
];

/// Environment snapshot provider used for credentials and `bash` grants.
type EnvironmentSource = Arc<dyn Fn() -> BTreeMap<String, String> + Send + Sync>;

/// Host configuration that enables in-process [`AgentKind::Harness`] turns.
///
/// Each session keeps its durable harness history in
/// `<data_root>/<session id>/`, outside the session worktree; hosts remove
/// that directory when they delete the session. Its `tmp` directory is the
/// `TMPDIR` and tool cache of the session's commands, which cannot read the
/// rest of the data root; utility prompts get a fresh one each.
///
/// `bash` runs inside the native sandbox, which needs the host to call
/// [`super::dispatch_sandbox_helper`] first in `main`; where the sandbox
/// cannot run, commands run without it and every turn reports why.
#[derive(Clone)]
pub struct NativeHarnessConfig {
    /// Directory of the per-project Cargo caches session turns reuse, or
    /// `None` when sessions download their own dependencies.
    cargo_cache_root: Option<PathBuf>,
    /// Cap every session turn and utility run draws its model requests
    /// from, or `None` for uncapped runs.
    cost_cap: Option<HarnessCostCap>,
    data_root: PathBuf,
    environment: EnvironmentSource,
    /// Whether this process already removed the utility temporary
    /// directories earlier processes left behind.
    swept_utility_directories: Arc<AtomicBool>,
}

impl NativeHarnessConfig {
    /// Configures harness storage under `data_root`, reading provider
    /// settings from the process environment.
    pub fn new(data_root: PathBuf) -> Self {
        Self::with_environment(data_root, process_environment)
    }

    /// Configures harness storage under `data_root` with an explicit
    /// environment source for provider settings and `bash` grants. A
    /// relative `data_root` is resolved against the current directory.
    ///
    /// Provider API keys come from the API key file the environment
    /// locates, `auth/api_keys.json` in Agentty's data directory:
    /// `AGENTTY_ROOT`, else `~/.agentty`. A key variable is only imported into
    /// that file.
    pub fn with_environment(
        data_root: PathBuf,
        environment: impl Fn() -> BTreeMap<String, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            cargo_cache_root: None,
            cost_cap: None,
            data_root: std::path::absolute(&data_root).unwrap_or(data_root),
            environment: Arc::new(environment),
            swept_utility_directories: Arc::default(),
        }
    }

    /// Makes session turns reuse the per-project Cargo caches under
    /// `cache_root`, which the host fills through
    /// [`super::TrustedCargoCache::refresh`] with the same root. A relative
    /// `cache_root` is resolved against the current directory.
    #[must_use]
    pub fn with_trusted_cargo_cache(mut self, cache_root: PathBuf) -> Self {
        self.cargo_cache_root = Some(std::path::absolute(&cache_root).unwrap_or(cache_root));

        self
    }

    /// Makes every session turn and utility run draw its model requests
    /// from `cost_cap`, whose clones share one account; keep a clone to
    /// read what the runs spent.
    #[must_use]
    pub fn with_cost_cap(mut self, cost_cap: HarnessCostCap) -> Self {
        self.cost_cap = Some(cost_cap);

        self
    }

    /// Returns the cap every run draws from, if any.
    pub(crate) fn cost_cap(&self) -> Option<&HarnessCostCap> {
        self.cost_cap.as_ref()
    }

    /// Runs `request`'s command with Bash in its folder inside the sandbox
    /// its scope selects. [`CommandScope::Session`] uses the grants,
    /// environment, and temporary directory of the session's own commands,
    /// and, where the native sandbox cannot run, runs without it with the
    /// warning a session turn reports. [`CommandScope::Workspace`] uses a
    /// utility prompt's grants in the folder with a fresh temporary
    /// directory, and refuses where the native sandbox cannot run. Hosts use
    /// it for commands they run on their own behalf over content commands
    /// could have written, such as the repository's Git hooks.
    ///
    /// # Errors
    /// Returns an error for an invalid folder, session id, or command, when
    /// a workspace command cannot run inside the native sandbox, or when the
    /// command cannot be run at all; a command that runs and fails is
    /// reported through its exit code instead.
    pub async fn run_session_command(
        &self,
        request: SessionCommandRequest,
    ) -> Result<SessionCommandOutput, String> {
        let environment = self.environment_in(&request.folder).await;
        let repository = repository(&request.folder, &environment)?;
        // Kept until the command ends; dropping it removes a workspace
        // command's temporary directory.
        let (sandbox, policy, _temporary_directory) = self
            .command_sandbox(&request.scope, &request.folder, &environment)
            .await?;
        let configuration = bash_config(
            &environment,
            &ToolEnvironment::default(),
            &sandbox,
            SESSION_COMMAND_TIMEOUT,
            BashConfig::MAX_CAPTURE_BYTES,
        )?;
        let command =
            BashArguments::new(request.command).map_err(failure("Invalid session command"))?;
        let run = run_command(&configuration, policy, &repository, &command)
            .await
            .map_err(failure("Failed to run the session command"))?;

        Ok(SessionCommandOutput {
            exit_code: run.outcome.exit.exit_code,
            output: command_output(&run.outcome),
            sandbox: sandbox_state(run.warning.as_ref()),
        })
    }

    /// Returns a fresh environment snapshot, before stored API keys replace
    /// its key variables.
    pub(crate) fn environment(&self) -> BTreeMap<String, String> {
        (self.environment)()
    }

    /// Returns [`Self::environment`] for a turn or command run in `folder`.
    /// It names a directory to record provider exchanges to only when that
    /// directory overlaps neither `folder`, the harness storage, nor
    /// Agentty's data directory, which commands can write or Agentty keeps
    /// to itself; a refused directory is reported once as a turn notice.
    pub(crate) async fn environment_in(&self, folder: &Path) -> BTreeMap<String, String> {
        let mut environment = self.environment();
        let home = agentty_home(&environment);
        let reserved = [
            Some(self.data_root.as_path()),
            Some(folder),
            home.as_deref(),
        ];
        let reserved = reserved.into_iter().flatten().collect::<Vec<_>>();
        exchange_recording::vet(&mut environment, &reserved).await;

        environment
    }

    /// Creates and returns the session database path.
    ///
    /// # Errors
    /// Returns an error for an identifier that is not one path component or
    /// when the session directory cannot be created.
    pub(crate) async fn session_database(&self, session_id: &str) -> Result<PathBuf, String> {
        if !is_single_path_component(session_id) {
            return Err(format!("Invalid harness session id `{session_id}`."));
        }
        let directory = self.data_root.join(session_id);
        tokio::fs::create_dir_all(&directory)
            .await
            .map_err(|error| format!("Failed to create the harness session directory: {error}"))?;

        Ok(directory.join(SESSION_DATABASE_FILE))
    }

    /// Returns every settled turn of the session's durable harness history,
    /// oldest first, read without a model; a session that never ran a
    /// harness turn has none.
    ///
    /// Opening the database can apply pending migrations, and the read
    /// settles turns whose lease expired, so it may write and wait on the
    /// database's busy timeout; run it off any foreground task.
    ///
    /// # Errors
    /// Returns an error for an identifier that is not one path component,
    /// or when the session database exists but cannot be read.
    pub async fn session_transcript(
        &self,
        session_id: &str,
    ) -> Result<Vec<TranscriptTurn>, String> {
        if !is_single_path_component(session_id) {
            return Err(format!("Invalid harness session id `{session_id}`."));
        }
        let database = self.data_root.join(session_id).join(SESSION_DATABASE_FILE);
        if !tokio::fs::try_exists(&database).await.unwrap_or(false) {
            return Ok(Vec::new());
        }
        let store = SqliteStore::open(&database)
            .await
            .map_err(failure("Failed to open the harness session history"))?;

        let records = match store.transcript(session_id, TurnRange::All).await {
            Err(SessionError::NotFound { .. }) => Vec::new(),
            result => result.map_err(failure("Failed to read the harness session history"))?,
        };

        Ok(records.into_iter().map(transcript::turn).collect())
    }

    /// Returns the sandbox of the session's commands run in `folder`, with
    /// the session's own temporary directory, which keeps one path for the
    /// session's lifetime because the harness fingerprints it into the
    /// policy, and goes with the session's harness directory. When
    /// `host_caches` shares the host's caches, commands use the host's
    /// dependency caches, Cargo's included; otherwise, or where the host's
    /// Cargo caches cannot be shared, and when the host keeps Cargo caches
    /// and passes the project's `main_checkout`, its `CARGO_HOME` receives
    /// copies from that project's cache. Each call prepares the directory
    /// anew, so the choice can change between turns.
    ///
    /// # Errors
    /// Returns an error for an invalid session id or when the directory
    /// cannot be prepared.
    pub(crate) async fn session_sandbox(
        &self,
        session_id: &str,
        folder: &Path,
        main_checkout: Option<&Path>,
        host_caches: HostCacheSharing,
        environment: &BTreeMap<String, String>,
    ) -> Result<CommandSandbox, String> {
        let database = self.session_database(session_id).await?;
        let temporary_directory = database.with_file_name(SESSION_TEMPORARY_DIRECTORY);
        tokio::fs::create_dir_all(&temporary_directory)
            .await
            .map_err(|error| {
                format!("Failed to create the harness temporary directory: {error}")
            })?;
        let cargo_cache = self
            .cargo_cache_root
            .as_deref()
            .zip(main_checkout)
            .map(|(root, main_checkout)| TrustedCargoCache::for_project(root, main_checkout));

        CommandSandbox::prepare(
            &self.data_root,
            temporary_directory,
            folder,
            environment,
            cargo_cache,
            host_caches,
        )
        .await
    }

    /// Returns the sandbox of one utility prompt's commands run in
    /// `workspace`, with a fresh temporary directory removed when the
    /// returned guard drops; utility prompts never share the host's caches. The
    /// first call of this process first removes the directories earlier
    /// processes left behind, which only one process per data root can own.
    ///
    /// # Errors
    /// Returns an error when the directory cannot be created or prepared.
    pub(crate) async fn utility_sandbox(
        &self,
        workspace: &Path,
        environment: &BTreeMap<String, String>,
    ) -> Result<(CommandSandbox, tempfile::TempDir), String> {
        let parent = self.data_root.join(UTILITY_TEMPORARY_PARENT);
        if !self.swept_utility_directories.swap(true, Ordering::SeqCst) {
            let _ = tokio::fs::remove_dir_all(&parent).await;
        }
        let directory = tokio::task::spawn_blocking(move || {
            std::fs::create_dir_all(&parent)
                .and_then(|()| tempfile::Builder::new().prefix("run-").tempdir_in(&parent))
        })
        .await
        .map_err(io::Error::other)
        .flatten()
        .map_err(|error| format!("Failed to create the harness temporary directory: {error}"))?;
        let sandbox = CommandSandbox::prepare(
            &self.data_root,
            directory.path().to_path_buf(),
            workspace,
            environment,
            None,
            HostCacheSharing::PerSession,
        )
        .await?;

        Ok((sandbox, directory))
    }

    /// Returns the sandbox of one host command in `folder` that `scope`
    /// selects, the policy for a host where the native sandbox cannot run,
    /// and the command's own temporary directory, if any, removed when it
    /// drops. Scopes other than a session's get the refusing workspace
    /// sandbox. A session command copies nothing new from the Cargo cache;
    /// it reuses what the session's turns already copied.
    ///
    /// # Errors
    /// Returns an error for an invalid session id or when the sandbox
    /// cannot be prepared.
    async fn command_sandbox(
        &self,
        scope: &CommandScope,
        folder: &Path,
        environment: &BTreeMap<String, String>,
    ) -> Result<(CommandSandbox, Sandbox, Option<tempfile::TempDir>), String> {
        let CommandScope::Session {
            host_caches,
            session_id,
        } = scope
        else {
            let (sandbox, directory) = self.utility_sandbox(folder, environment).await?;

            return Ok((sandbox, UTILITY_SANDBOX, Some(directory)));
        };
        let sandbox = self
            .session_sandbox(session_id, folder, None, *host_caches, environment)
            .await?;

        Ok((sandbox, SESSION_SANDBOX, None))
    }
}

/// Returns the process environment, skipping variables that are not valid
/// Unicode.
pub(crate) fn process_environment() -> BTreeMap<String, String> {
    unicode_environment(env::vars_os())
}

/// Returns the harness models a user can choose: the models the local
/// OpenAI-compatible server serves, plus `OPENAI_COMPATIBLE_MODEL` when the
/// server does not list it, then the paid hosted catalog models with the
/// API key, variable, or sign-in each still needs. `is_signed_in` reports
/// whether a sign-in provider's credential file holds a usable sign-in.
///
/// Listing the local server is bounded by short request timeouts; an
/// unreachable server contributes no discovered models.
pub(crate) async fn harness_models(
    environment: &BTreeMap<String, String>,
    is_signed_in: impl Fn(&Path) -> bool,
) -> Vec<HarnessModelOption> {
    let mut options = local_models(environment).await;
    options.extend(
        AgentKind::Harness
            .models()
            .iter()
            .filter_map(|model| hosted_model(*model, environment, &is_signed_in)),
    );

    options
}

/// Returns the served local models, with the configured model first when the
/// server does not list it.
async fn local_models(environment: &BTreeMap<String, String>) -> Vec<HarnessModelOption> {
    let server = match ModelProvider::OpenAiCompatible.local_server(lookup(environment)) {
        Ok(server) => server,
        Err(error) => {
            tracing::warn!(%error, "the local server's models are not listed");

            None
        }
    };
    let inventory = async { server?.inventory().await.ok() }.await;
    let kind = inventory
        .as_ref()
        .map_or(LocalServerKind::OpenAiCompatible, |inventory| {
            inventory.kind
        });
    let provider = kind.display_name();
    let configured_window = configured_context_window(environment);
    // Ollama's running window is read before each turn, loading the model
    // first, so no declared or default window stands in for one it has not
    // reported yet.
    let unreported_window = if kind == LocalServerKind::Ollama {
        None
    } else {
        configured_window
    };
    let local_option = |model: AgentModel, status: HarnessModelStatus| HarnessModelOption {
        configured_context_window: unreported_window,
        context_window: None,
        cost: ModelCost::Local,
        loaded_context_window: None,
        model,
        provider: provider.to_string(),
        status,
        trains_on_prompts: false,
    };
    let mut options = inventory
        .map_or_else(Vec::new, |inventory| inventory.models)
        .into_iter()
        .filter_map(|served| {
            let status = if served.supports_tools == Some(false) {
                HarnessModelStatus::NoToolSupport
            } else {
                HarnessModelStatus::Ready
            };

            let (configured_context_window, loaded_context_window) =
                match served.running_model(kind) {
                    Some(running) => turn_context_window(environment, configured_window, running),
                    None => (unreported_window, None),
                };

            Some(HarnessModelOption {
                configured_context_window,
                context_window: served.context_window,
                loaded_context_window,
                ..local_option(
                    AgentModel::OpenAiCompatible(ServedModel::new(&served.id)?),
                    status,
                )
            })
        })
        .collect::<Vec<_>>();
    let configured = nonblank(environment, OPENAI_COMPATIBLE_MODEL_ENV)
        .and_then(ServedModel::new)
        .map(AgentModel::OpenAiCompatible);
    if let Some(configured) = configured
        && !options.iter().any(|option| option.model == configured)
    {
        options.insert(0, local_option(configured, HarnessModelStatus::Ready));
    }

    options
}

/// Returns the context window turns use on a local server that reports none:
/// the one `OPENAI_COMPATIBLE_CONTEXT_WINDOW` declares, else the harness
/// default.
/// Returns `None` for an invalid declared profile, which the turn reports.
fn configured_context_window(
    environment: &BTreeMap<String, String>,
) -> Option<ConfiguredContextWindow> {
    let window = ModelProvider::OpenAiCompatible
        .declared_profile("", lookup(environment))
        .ok()
        .flatten()?
        .context_window_tokens();
    if has_value(environment, OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV) {
        return Some(ConfiguredContextWindow::Declared(window));
    }

    Some(ConfiguredContextWindow::Default(window))
}

/// Returns the context window a turn uses on a model its server reports
/// `running` for, as the harness sizes it: the declared window when it is
/// the one that applies, else the reported one, bounded like the turn's.
fn turn_context_window(
    environment: &BTreeMap<String, String>,
    configured_window: Option<ConfiguredContextWindow>,
    running: RunningModel,
) -> (Option<ConfiguredContextWindow>, Option<u64>) {
    let window = ModelProvider::OpenAiCompatible
        .reported_profile(lookup(environment), running)
        .ok()
        .flatten()
        .map_or(running.context_window, ModelProfile::context_window_tokens);
    match configured_window {
        Some(ConfiguredContextWindow::Declared(declared)) if declared == window => {
            (configured_window, Some(window))
        }
        _ => (None, Some(window)),
    }
}

/// Returns one paid catalog model with the API key, variable, or sign-in its
/// provider still needs, or `None` for a model no built-in provider serves.
fn hosted_model(
    model: AgentModel,
    environment: &BTreeMap<String, String>,
    is_signed_in: impl Fn(&Path) -> bool,
) -> Option<HarnessModelOption> {
    let selection = ModelSelection::resolve_known(model.as_str()).ok()?;
    let provider = selection.provider;
    let cost = model_cost(provider.cost_tier(&selection.model)?);
    let status = configuration_status(provider, environment, is_signed_in);

    Some(HarnessModelOption {
        configured_context_window: None,
        context_window: selection
            .profile(environment, None)
            .ok()
            .map(ModelProfile::context_window_tokens),
        cost,
        loaded_context_window: None,
        model,
        provider: provider_display_name(provider).to_string(),
        status,
        trains_on_prompts: provider.trains_on_prompts(&selection.model),
    })
}

/// Returns the cost Agentty shows for a model of the harness catalog's
/// price class `tier`; a tier added to the catalog later shows as standard.
fn model_cost(tier: CostTier) -> ModelCost {
    match tier {
        CostTier::Local => ModelCost::Local,
        CostTier::Plan => ModelCost::Plan,
        CostTier::Cheap => ModelCost::Cheap,
        CostTier::Premium => ModelCost::Premium,
        _ => ModelCost::Standard,
    }
}

/// Returns the name users know a hosted provider by, or the provider
/// identifier for a provider the harness adds later.
fn provider_display_name(provider: ModelProvider) -> &'static str {
    const DISPLAY_NAMES: [(ModelProvider, &str); 12] = [
        (ModelProvider::Anthropic, "Anthropic"),
        (ModelProvider::ChatGpt, "ChatGPT plan"),
        (ModelProvider::DeepSeek, "DeepSeek"),
        (ModelProvider::Gemini, "Google AI Studio"),
        (ModelProvider::Kimi, "Kimi"),
        (ModelProvider::MiniMax, "MiniMax"),
        (ModelProvider::Muse, "Muse"),
        (ModelProvider::OpenAi, "OpenAI"),
        (
            ModelProvider::OpenAiCompatible,
            LocalServerKind::OpenAiCompatible.display_name(),
        ),
        (ModelProvider::Qwen, "Qwen"),
        (ModelProvider::Tencent, "Tencent TokenHub"),
        (ModelProvider::Zai, "Z.ai"),
    ];

    DISPLAY_NAMES
        .iter()
        .find(|(known, _)| *known == provider)
        .map_or(provider.as_str(), |(_, name)| name)
}

/// Returns the context window and response limit `selection`'s server
/// reports for its model, or `None` for hosted providers and servers that
/// report no window.
///
/// Ollama loads the model first when needed, as the turn's first request
/// would. A server that cannot be queried is logged and answers with its
/// last report in this process, when it gave one. Without one, or when the
/// server reports no window, nothing is reported, leaving the declared or
/// default profile and the turn's own request to surface a failure.
///
/// # Errors
/// Returns an actionable error when the server runs the model with a window
/// too small for harness turns, which Ollama would otherwise fill by
/// silently dropping the start of the conversation, or lists one for it
/// that `OPENAI_COMPATIBLE_CONTEXT_WINDOW` does not replace.
pub(crate) async fn running_model(
    selection: &ModelSelection,
    environment: &BTreeMap<String, String>,
) -> Result<Option<RunningModel>, String> {
    let model = &selection.model;
    let server = match selection.provider.local_server(lookup(environment)) {
        Ok(Some(server)) => server,
        Ok(None) => return Ok(None),
        Err(error) => {
            tracing::warn!(%model, %error, "context window lookup failed; using the declared or default one");

            return Ok(None);
        }
    };
    let provider = selection.provider;
    let base_url = nonblank(environment, provider.base_url_environment())
        .or(provider.default_base_url())
        .unwrap_or_default();
    let report_key = (base_url.to_string(), model.clone());
    let running = match server.running_model(model).await {
        Ok(Some(running)) => {
            lock_reported_models().insert(report_key, running);

            running
        }
        Ok(None) => {
            // A server that stopped reporting a window must not keep an
            // earlier, possibly larger, one alive for later failures.
            lock_reported_models().remove(&report_key);
            tracing::info!(%model, "server reports no context window; using the declared or default one");

            return Ok(None);
        }
        Err(error) => {
            let Some(remembered) = lock_reported_models().get(&report_key).copied() else {
                tracing::warn!(%model, %error, "context window lookup failed; using the declared or default one");

                return Ok(None);
            };
            tracing::warn!(%model, %error, "context window lookup failed; reusing the server's last report");

            remembered
        }
    };
    let window = running.context_window;
    tracing::info!(%model, window, is_loaded = running.is_loaded, "server reports the context window");
    if window >= MINIMUM_RUNNING_CONTEXT_WINDOW {
        return Ok(Some(running));
    }
    if running.is_loaded && running.server != LocalServerKind::Ollama {
        return Err(format!(
            "The server enforces a {window}-token context window for `{model}`, below the \
             {MINIMUM_RUNNING_CONTEXT_WINDOW} tokens harness turns need. Raise the server's \
             context length for the model, or pick another model with `/model`."
        ));
    }
    if running.is_loaded {
        return Err(format!(
            "The local server runs `{model}` with a {window}-token context window, below the \
             {MINIMUM_RUNNING_CONTEXT_WINDOW} tokens harness turns need, so it would drop the \
             start of the conversation. Restart Ollama with `OLLAMA_CONTEXT_LENGTH=32768` (or \
             raise the context length in the Ollama app's settings), or pick another model with \
             `/model`."
        ));
    }
    if has_value(environment, OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV) {
        return Ok(Some(running));
    }

    Err(format!(
        "The server lists `{model}` with a {window}-token context window, below the \
         {MINIMUM_RUNNING_CONTEXT_WINDOW} tokens harness turns need. Pick another model with \
         `/model`, or set `{OPENAI_COMPATIBLE_CONTEXT_WINDOW_ENV}` to the window the server \
         really runs it with."
    ))
}

/// Locks the last reports local servers gave, which hold no invariant a
/// panicking holder could break.
fn lock_reported_models() -> MutexGuard<'static, HashMap<(String, String), RunningModel>> {
    REPORTED_MODELS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Reads `environment` as the lookup the harness provider catalog expects.
pub(super) fn lookup(
    environment: &BTreeMap<String, String>,
) -> impl FnMut(&str) -> Result<String, env::VarError> + '_ {
    |name| {
        environment
            .get(name)
            .cloned()
            .ok_or(env::VarError::NotPresent)
    }
}

/// Returns the `ChatGPT` credential file Agentty signs in to and reads,
/// shared with `ag-harness login chatgpt` through
/// [`chatgpt_shared_auth_file`]: `CHATGPT_AUTH_FILE`, else `auth/chatgpt.json`
/// under `AGENTTY_ROOT` or `~/.agentty`, or `None` when none of them is set.
pub(super) fn chatgpt_auth_file(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    chatgpt_shared_auth_file(lookup(environment))
}

/// Returns Agentty's data directory as `agentty` reads it, through
/// [`agentty_data_dir`].
pub(super) fn agentty_home(environment: &BTreeMap<String, String>) -> Option<PathBuf> {
    agentty_data_dir(lookup(environment))
}

/// Keeps the variables whose name and value are both valid Unicode.
fn unicode_environment(
    variables: impl IntoIterator<Item = (OsString, OsString)>,
) -> BTreeMap<String, String> {
    variables
        .into_iter()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .collect()
}

/// Returns whether a provider can serve requests now: a sign-in provider
/// needs a usable sign-in, as `is_signed_in` reports; another needs a base
/// URL unless it has a default, then its stored API key unless optional.
/// The base URL is checked first so that a provider asks for a key only
/// when saving one makes it ready.
fn configuration_status(
    provider: ModelProvider,
    environment: &BTreeMap<String, String>,
    is_signed_in: impl Fn(&Path) -> bool,
) -> HarnessModelStatus {
    if provider.requires_sign_in() {
        let signed_in =
            chatgpt_auth_file(environment).is_some_and(|auth_file| is_signed_in(&auth_file));

        return if signed_in {
            HarnessModelStatus::Ready
        } else {
            HarnessModelStatus::SignInRequired(CHATGPT_SIGN_IN_COMMAND)
        };
    }
    if provider.default_base_url().is_none()
        && !has_value(environment, provider.base_url_environment())
    {
        return HarnessModelStatus::MissingConfiguration(provider.base_url_environment());
    }
    if provider.requires_api_key() && !has_value(environment, provider.api_key_environment()) {
        return HarnessModelStatus::ApiKeyRequired(provider.as_str());
    }

    HarnessModelStatus::Ready
}

/// Returns the trimmed value of `name`, or `None` when it is unset or blank.
fn nonblank<'a>(environment: &'a BTreeMap<String, String>, name: &str) -> Option<&'a str> {
    environment
        .get(name)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
}

/// Returns whether `name` holds a nonblank value.
fn has_value(environment: &BTreeMap<String, String>, name: &str) -> bool {
    nonblank(environment, name).is_some()
}

/// One harness model resolved to its built-in provider and the model id
/// sent to it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ModelSelection {
    model: String,
    provider: ModelProvider,
}

impl ModelSelection {
    /// Resolves an Agentty harness model id to its provider. A served
    /// `openai-compatible/<model>` id resolves to that model, and the bare
    /// `openai-compatible` id to the model `OPENAI_COMPATIBLE_MODEL` names.
    ///
    /// # Errors
    /// Returns an error when no built-in provider serves `model`, or when
    /// `OPENAI_COMPATIBLE_MODEL` is unset for `openai-compatible`.
    pub(crate) fn resolve(
        model: &str,
        environment: &BTreeMap<String, String>,
    ) -> Result<Self, String> {
        let Some(AgentModel::OpenAiCompatible(served)) = AgentKind::Harness.parse_model(model)
        else {
            return Self::resolve_known(model);
        };
        if let Some(name) = served.name() {
            return Ok(Self {
                model: name.to_string(),
                provider: ModelProvider::OpenAiCompatible,
            });
        }
        let served = nonblank(environment, OPENAI_COMPATIBLE_MODEL_ENV).ok_or_else(|| {
            format!(
                "Cannot use harness model `{model}`: {OPENAI_COMPATIBLE_MODEL_ENV} is unset. Pick \
                 a local model with `/model`, or set it to the model your OpenAI-compatible \
                 server serves, such as `qwen3:latest`, before starting Agentty."
            )
        })?;

        Ok(Self {
            model: served.to_string(),
            provider: ModelProvider::OpenAiCompatible,
        })
    }

    /// Resolves a recorded registration key such as `kimi/kimi-k3`,
    /// `chatgpt/gpt-6.1-sol`, or `openai-compatible/qwen3:latest`, or `None`
    /// for a key without a known provider and model.
    pub(crate) fn from_key(key: &str) -> Option<Self> {
        let (provider, model) = key.split_once('/')?;
        if provider == ModelProvider::OpenAiCompatible.as_str() {
            return (!model.trim().is_empty()).then(|| Self {
                model: model.to_string(),
                provider: ModelProvider::OpenAiCompatible,
            });
        }
        // A ChatGPT-plan model id is its key, `chatgpt/<model>`.
        let id = if provider == ModelProvider::ChatGpt.as_str() {
            key
        } else {
            model
        };

        Self::resolve_known(id)
            .ok()
            .filter(|selection| selection.key() == key)
    }

    /// Resolves the registration key a stored session was recorded under,
    /// such as `kimi/kimi-k3`, to its provider and model, even when the
    /// catalog no longer lists the model, so a session recorded on a
    /// retired model can still be resumed and switched. `None` for a key
    /// without a known provider or a model. Use only to build
    /// [`Self::resume_only_harness`].
    pub(crate) fn from_recorded_key(key: &str) -> Option<Self> {
        let (provider, model) = key.split_once('/')?;
        let provider = provider.parse::<ModelProvider>().ok()?;

        (!model.trim().is_empty()).then(|| Self {
            model: model.to_string(),
            provider,
        })
    }

    /// Resolves a catalog model id to the built-in provider listing it. A
    /// `chatgpt/<model>` id resolves only to [`ModelProvider::ChatGpt`], and
    /// a bare id never does, so the `ChatGPT` plan and API-billed `OpenAI`
    /// never stand in for each other.
    fn resolve_known(model: &str) -> Result<Self, String> {
        let unknown = || format!("The harness does not serve model `{model}`.");
        if let Some(plan_model) = model
            .strip_prefix(ModelProvider::ChatGpt.as_str())
            .and_then(|rest| rest.strip_prefix('/'))
        {
            return ModelProvider::ChatGpt
                .known_models()
                .contains(&plan_model)
                .then(|| Self {
                    model: plan_model.to_string(),
                    provider: ModelProvider::ChatGpt,
                })
                .ok_or_else(unknown);
        }

        ModelProvider::all()
            .iter()
            .copied()
            .filter(|provider| !provider.requires_sign_in())
            .find(|provider| provider.known_models().contains(&model))
            .map(|provider| Self {
                model: model.to_string(),
                provider,
            })
            .ok_or_else(unknown)
    }

    /// Returns the stable registry key.
    pub(crate) fn key(&self) -> String {
        format!("{}/{}", self.provider, self.model)
    }

    /// Returns this model's entry in the harness provider catalog, with its
    /// list prices and declared profile, or `None` for a model the catalog
    /// does not describe, such as one a local server serves.
    pub(crate) fn catalog_spec(&self) -> Option<ModelSpec> {
        self.provider.model_spec(&self.model)
    }

    /// Returns the catalog entry of the API model a plan-billed model
    /// mirrors: for a `ChatGPT` plan model, the same-named `OpenAI` API
    /// model, whose list prices give the plan usage's API equivalent. Other
    /// models, and plan models without an API twin, return `None`.
    pub(crate) fn api_twin_spec(&self) -> Option<ModelSpec> {
        (self.provider == ModelProvider::ChatGpt)
            .then(|| ModelProvider::OpenAi.model_spec(&self.model))
            .flatten()
    }

    /// Returns the context window turns on this model are fitted to, as
    /// [`Self::profile`] resolves it, or `None` for an invalid
    /// environment-declared profile.
    pub(crate) fn context_window(
        &self,
        environment: &BTreeMap<String, String>,
        running_model: Option<RunningModel>,
    ) -> Option<u64> {
        self.profile(environment, running_model)
            .ok()
            .map(ModelProfile::context_window_tokens)
    }

    /// Returns the Agentty model id of the registration key `key`, as users
    /// pick the model: `ChatGPT` plan and local server models keep their
    /// provider, as in `chatgpt/gpt-6-luna`, and other cataloged models are
    /// bare, as in `gpt-6-luna`. An unknown key is returned unchanged.
    pub(crate) fn model_id_of(key: &str) -> String {
        match Self::from_key(key) {
            Some(selection)
                if !matches!(
                    selection.provider,
                    ModelProvider::ChatGpt | ModelProvider::OpenAiCompatible
                ) =>
            {
                selection.model
            }
            _ => key.to_string(),
        }
    }

    /// Returns the model that writes compaction summaries for sessions
    /// running on this selection in its place: `requested`, such as the
    /// user's Default Fast Model, when it resolves to another harness model
    /// whose provider can serve requests now, as `is_signed_in` reports for a
    /// sign-in provider, and that declares structured output for the summary
    /// schema. Otherwise returns `None`, so the session's own model
    /// summarizes, and logs why a requested model was passed over.
    pub(crate) fn summary_model(
        &self,
        requested: Option<&str>,
        environment: &BTreeMap<String, String>,
        is_signed_in: impl Fn(&Path) -> bool,
    ) -> Option<Self> {
        let requested = requested?;
        let rejection = match Self::resolve(requested, environment) {
            Err(error) => error,
            Ok(candidate) if candidate == *self => return None,
            Ok(candidate) => {
                match configuration_status(candidate.provider, environment, is_signed_in) {
                    HarnessModelStatus::Ready
                        if candidate
                            .provider
                            .capabilities(&candidate.model)
                            .is_some_and(Capabilities::structured_output) =>
                    {
                        return Some(candidate);
                    }
                    HarnessModelStatus::Ready => "it declares no structured output".to_string(),
                    status => format!("it is not ready ({status:?})"),
                }
            }
        };
        tracing::warn!(summary_model = requested, %rejection, "summarizing on the session model");

        None
    }

    /// Returns the model that answers the questions sessions running on
    /// this selection delegate, in its place: `requested`, written as a
    /// session's model is, or `None` when it names this selection itself.
    ///
    /// # Errors
    /// Returns an error naming `requested` and why it cannot answer
    /// delegated questions: no harness provider serves it, another provider
    /// than this selection's serves it, so what a child reads would leave
    /// the session's provider, the harness provider catalog does not list
    /// it, as for a local server's model, or it declares no tool calls.
    pub(crate) fn delegate_model(
        &self,
        requested: &str,
        environment: &BTreeMap<String, String>,
    ) -> Result<Option<Self>, String> {
        let refused = |reason: String| format!("Cannot delegate to model `{requested}`: {reason}");
        let candidate = Self::resolve(requested, environment).map_err(refused)?;
        if candidate == *self {
            return Ok(None);
        }
        let makes_tool_calls = candidate
            .provider
            .capabilities(&candidate.model)
            .is_some_and(Capabilities::tool_calls);
        let refusal = [
            (
                candidate.provider != self.provider,
                format!(
                    "provider `{}` serves it, and delegated questions stay with the session \
                     model's provider `{}`.",
                    candidate.provider, self.provider
                ),
            ),
            (
                candidate.catalog_spec().is_none(),
                "the harness provider catalog does not list it.".to_string(),
            ),
            (!makes_tool_calls, "it declares no tool calls.".to_string()),
        ]
        .into_iter()
        .find_map(|(is_refused, reason)| is_refused.then_some(reason));

        match refusal {
            Some(reason) => Err(refused(reason)),
            None => Ok(Some(candidate)),
        }
    }

    /// Registers this model's provider client under its key.
    ///
    /// # Errors
    /// Returns an actionable error when credentials or the endpoint are
    /// missing, or the registration is invalid.
    pub(crate) fn registry(
        &self,
        environment: &BTreeMap<String, String>,
        running_model: Option<RunningModel>,
    ) -> Result<ModelRegistry, String> {
        let model = self.client(environment)?;

        self.register(model, self.profile(environment, running_model)?)
    }

    /// Returns this model's catalog entry as the harness provider catalog
    /// declares it, with its prices, profile, and output limit, so the
    /// requests it answers in a session model's place, as a summary model
    /// or for delegated questions, are priced at its own prices.
    ///
    /// # Errors
    /// Returns an actionable error when credentials or the endpoint are
    /// missing, or the entry is invalid.
    fn catalog_entry(&self, environment: &BTreeMap<String, String>) -> Result<ModelHandle, String> {
        let id = ModelId::cataloged(self.provider, &self.model);
        let spec = self.provider.model_spec(&self.model).ok_or_else(|| {
            format!(
                "The harness provider catalog does not list model `{}`.",
                self.key()
            )
        })?;

        ModelCatalog::builder()
            .model(spec, self.client(environment)?)
            .build()
            .and_then(|catalog| catalog.resolve(&ModelSelector::Id(id)))
            .map_err(failure("Invalid harness catalog model"))
    }

    /// Returns this model's provider client. Provider-call budgets are
    /// charged once per run by the turn, not per model request here.
    ///
    /// # Errors
    /// Returns an actionable error when credentials or the endpoint are
    /// missing.
    fn client(&self, environment: &BTreeMap<String, String>) -> Result<Arc<dyn Model>, String> {
        let mut configuration = ModelConfiguration::new(self.provider, &self.model);
        // Only the `ChatGPT` provider reads a sign-in, and the harness keeps
        // no default location for it.
        if self.provider.requires_sign_in()
            && let Some(auth_file) = chatgpt_auth_file(environment)
        {
            configuration = configuration.auth_file(auth_file);
        }
        // The recording is asked for below, so that it reports to the turn
        // instead of standard error, which a terminal UI draws over.
        let mut variables = lookup(environment);
        let client = configuration
            .client_from_environment(|name| {
                if name == EXCHANGE_DIRECTORY_ENV {
                    return Err(env::VarError::NotPresent);
                }

                variables(name)
            })
            .map(|client| match exchange_recording::directory(environment) {
                Some(directory) => {
                    client.with_reported_exchange_recording(directory, exchange_recording::report)
                }
                None => client,
            })
            .map_err(|error| {
                let remedy = if let ModelConfigurationError::InvalidBaseUrl { name, .. }
                | ModelConfigurationError::InvalidSwitch { name, .. } = &error
                {
                    format!("Fix {name} before starting Agentty.")
                } else if self.provider.requires_sign_in() {
                    format!("Run `{CHATGPT_SIGN_IN_COMMAND}`, then retry.")
                } else if self.provider.requires_api_key() {
                    "Pick the model with `/model` to paste its API key, then retry.".to_string()
                } else {
                    format!(
                        "Check {OPENAI_COMPATIBLE_MODEL_ENV} and {} before starting Agentty.",
                        self.provider.base_url_environment()
                    )
                };

                format!(
                    "Cannot use harness model `{}`: {error}. {remedy}",
                    self.model
                )
            })?;

        Ok(Arc::new(client))
    }

    /// Builds a harness for this model with Agentty's defaults, summarizing
    /// on `context.summary_model` when it is set and can serve summaries, as
    /// [`HarnessContext::apply_summary_model`] decides, and answering
    /// delegated questions on `context.delegate_model` when it is set.
    ///
    /// # Errors
    /// Returns the registration failure, or why the harness refuses the
    /// delegate model.
    pub(crate) fn harness(
        &self,
        context: &HarnessContext<'_>,
        observer: impl LifecycleObserver + 'static,
    ) -> Result<Harness, String> {
        let registry = self.registry(context.environment, context.running_model)?;
        let mut harness = self.harness_from(&registry, context, observer)?;
        context.apply_summary_model(|summary| harness.set_summary_model(summary));
        context.apply_delegate_model(|delegate| harness.set_delegate_model(delegate))?;

        Ok(harness)
    }

    /// Builds a harness that resumes a session recorded on this model without
    /// its provider credentials. Switch the session to another model before
    /// running a turn; this registration never sends a request.
    ///
    /// # Errors
    /// Returns the registration failure.
    pub(crate) fn resume_only_harness(
        &self,
        context: &HarnessContext<'_>,
        observer: impl LifecycleObserver + 'static,
    ) -> Result<Harness, String> {
        // A sign-in provider's client reads no credential until a request,
        // so it needs no stored sign-in here.
        let client = if self.provider.requires_sign_in() {
            ModelClient::chatgpt(ChatGptConfig {
                auth_file: PathBuf::new(),
                base_url: RESUME_ONLY_BASE_URL.to_string(),
                model: self.model.clone(),
            })
            .map_err(failure("Invalid resume-only harness model"))?
        } else {
            // Only the key gets a placeholder; any other setting the
            // provider reads keeps its default.
            let key_variable = self.provider.api_key_environment();
            ModelConfiguration::new(self.provider, &self.model)
                .base_url(RESUME_ONLY_BASE_URL)
                .client_from_environment(|name| {
                    (name == key_variable)
                        .then(|| RESUME_ONLY_API_KEY.to_string())
                        .ok_or(env::VarError::NotPresent)
                })
                .map_err(failure("Invalid resume-only harness model"))?
        };
        let metadata = client.metadata().clone();
        let profile = self.profile(context.environment, None)?;
        let registry = self.register(Arc::new(ResumeOnlyModel { metadata }), profile)?;

        self.harness_from(&registry, context, observer)
    }

    /// Registers `model` as the catalog entry of this selection's key, with
    /// `profile` and the capabilities the harness provider catalog declares
    /// for the model, under [`REGISTRATION_REVISION`]. A selection holds a
    /// cataloged model, one an OpenAI-compatible server serves, or, from
    /// [`Self::from_recorded_key`], a model the catalog dropped; that last
    /// kind declares no capabilities and is registered only by
    /// [`Self::resume_only_harness`], which never sends a request.
    ///
    /// The harness derives the same key, revision, and capabilities
    /// recorded sessions hold; prices are no part of that identity. The
    /// entry carries the catalog's list prices for a metered model, so the
    /// harness prices its requests, on events, `chat` spans, and stored turn
    /// usage, as [`super::usage::UsageMeter`] presents them. A `ChatGPT`
    /// plan model and a locally served one have no prices and stay
    /// unpriced. The entry also carries the catalog's output limit, which
    /// sizes each request's output bound. A run with a cost cap, set through
    /// [`NativeHarnessConfig::with_cost_cap`], uses these prices and this
    /// output limit to estimate each request before sending it.
    fn register(
        &self,
        model: Arc<dyn Model>,
        profile: ModelProfile,
    ) -> Result<ModelRegistry, String> {
        let id = ModelId::cataloged(self.provider, &self.model);
        let declared = self
            .provider
            .capabilities(&self.model)
            .unwrap_or(Capabilities::NONE);
        let spec = ModelSpec::new(id.clone())
            .with_provider(self.provider)
            .with_capabilities(declared)
            .with_profile(profile);
        let catalog = self.catalog_spec();
        let spec = match catalog.as_ref().and_then(ModelSpec::max_output) {
            Some(max_output) => spec.with_max_output(max_output),
            None => spec,
        };
        let spec = match catalog.and_then(|catalog| catalog.pricing()) {
            Some(pricing) => spec.with_pricing(pricing),
            None => spec,
        };
        let handle = ModelCatalog::builder()
            .model(spec, model)
            .build()
            .and_then(|catalog| catalog.resolve(&ModelSelector::Id(id)))
            .map_err(failure("Invalid harness model registration"))?;
        let mut registry = ModelRegistry::new();
        registry
            .register_catalog_entry(&handle, REGISTRATION_REVISION)
            .map_err(failure("Invalid harness model registration"))?;

        Ok(registry)
    }

    /// Builds a harness over this selection's registration in `registry`
    /// whose durable sessions, when `context.compacts`, compact their earlier
    /// turns automatically once replayed history nears the context budget or
    /// already leaves uncovered turns out, and otherwise evict them.
    ///
    /// A turn built inside a recording trace also exports the harness's
    /// `invoke_agent`, `chat`, and `execute_tool` spans beneath the current
    /// span; an untraced turn skips that projection.
    fn harness_from(
        &self,
        registry: &ModelRegistry,
        context: &HarnessContext<'_>,
        observer: impl LifecycleObserver + 'static,
    ) -> Result<Harness, String> {
        let context_policy = if context.compacts {
            ContextPolicy::auto_compact()
        } else {
            ContextPolicy::Evict
        };
        let harness = Harness::from_registry(registry, &self.key())
            .map_err(failure("Invalid harness model registration"))?
            .context_policy(context_policy)
            .repository(context.repository.clone())
            .sandbox(context.sandbox)
            .model_reasoning_effort(reasoning_effort(context.reasoning_level))
            .with_lifecycle_observer(traced(observer));
        let harness = if context.instruction_files {
            harness.instruction_files(match agentty_home(context.environment) {
                Some(home) => InstructionFiles::default().with_global(home.join(INSTRUCTION_FILE)),
                None => InstructionFiles::default(),
            })
        } else {
            harness
        };

        Ok(match &context.approval {
            Some(approval) => harness.approval(Arc::clone(approval)),
            None => harness,
        })
    }

    /// Returns the context profile sized to the window a local server
    /// reports for the model, else the one the harness provider catalog or the
    /// environment declares for this model, else the Agentty catalog model's
    /// declared profile, else the conservative fallback. Codex models served
    /// by the harness take the provider catalog's profile, not the one
    /// Agentty declares for Codex app-server compaction.
    ///
    /// # Errors
    /// Returns an error for an invalid environment-declared profile.
    fn profile(
        &self,
        environment: &BTreeMap<String, String>,
        running_model: Option<RunningModel>,
    ) -> Result<ModelProfile, String> {
        let declared = match running_model {
            Some(running) => self.provider.reported_profile(lookup(environment), running),
            None => self
                .provider
                .declared_profile(&self.model, lookup(environment)),
        }
        .map_err(failure("Invalid harness model profile"))?;

        Ok(declared
            .or_else(|| {
                AgentKind::Harness
                    .parse_model(&self.model)
                    .and_then(model_profile::declared)
            })
            .unwrap_or(FALLBACK_MODEL_PROFILE))
    }
}

/// Inputs shared by every harness built for one turn.
pub(crate) struct HarnessContext<'a> {
    /// Decides the calls that change state, such as `bash` commands that
    /// ask to leave the sandbox; `None` runs every offered tool unasked.
    pub(crate) approval: Option<Arc<dyn ApprovalHandler>>,
    /// Whether durable sessions compact their earlier turns automatically.
    pub(crate) compacts: bool,
    /// Model that answers delegated questions in place of the turn's model,
    /// resolved by [`ModelSelection::delegate_model`].
    pub(crate) delegate_model: Option<&'a ModelSelection>,
    /// Environment snapshot used for credentials.
    pub(crate) environment: &'a BTreeMap<String, String>,
    /// Whether the model is handed Agentty's global instruction file and
    /// the repository's own; a run answered from its prompt alone takes
    /// none.
    pub(crate) instruction_files: bool,
    /// Requested reasoning depth.
    pub(crate) reasoning_level: ReasoningLevel,
    /// Validated worktree available to tools.
    pub(crate) repository: &'a Repository,
    /// Context window and response limit the local server reports for the
    /// model, when known.
    pub(crate) running_model: Option<RunningModel>,
    /// How `bash` runs where the native sandbox cannot.
    pub(crate) sandbox: Sandbox,
    /// Model that writes compaction summaries in place of the turn's model,
    /// resolved by [`ModelSelection::summary_model`].
    pub(crate) summary_model: Option<&'a ModelSelection>,
}

impl HarnessContext<'_> {
    /// Hands the catalog entry of [`Self::summary_model`] to `apply`, which
    /// sets it on a harness or session. When the entry cannot be built or
    /// `apply` refuses it, logs why and leaves the session's own model
    /// summarizing rather than failing the turn.
    pub(crate) fn apply_summary_model(
        &self,
        apply: impl FnOnce(&ModelHandle) -> Result<(), HarnessError>,
    ) {
        let Some(summary_model) = self.summary_model else {
            return;
        };
        let applied = summary_model
            .catalog_entry(self.environment)
            .and_then(|entry| apply(&entry).map_err(|error| error.to_string()));
        if let Err(error) = applied {
            let summary_model = summary_model.key();
            tracing::warn!(%summary_model, %error, "summarizing on the session model");
        }
    }

    /// Hands the catalog entry of [`Self::delegate_model`] to `apply`, which
    /// sets it on a harness or session. The harness never stores the choice
    /// with a session, so every harness and every switched session of a
    /// turn takes it anew.
    ///
    /// # Errors
    /// Returns why the entry cannot be built or `apply` refuses it, naming
    /// the model: the user asked for it, so the turn fails rather than
    /// delegating to another model.
    pub(crate) fn apply_delegate_model(
        &self,
        apply: impl FnOnce(&ModelHandle) -> Result<(), HarnessError>,
    ) -> Result<(), String> {
        let Some(delegate_model) = self.delegate_model else {
            return Ok(());
        };
        let refused = |error: String| {
            format!(
                "Cannot delegate to model `{}`: {error}",
                ModelSelection::model_id_of(&delegate_model.key())
            )
        };
        let entry = delegate_model
            .catalog_entry(self.environment)
            .map_err(refused)?;

        apply(&entry).map_err(|error| refused(error.to_string()))
    }
}

/// Returns the instructions stored with new harness sessions.
pub(crate) fn system_prompt() -> &'static str {
    include_str!("../template/harness_system_prompt.txt").trim_end_matches('\n')
}

/// Returns the protocol output schema for one request profile and, for a
/// session turn, its kind, or every optional field for `None`, as for a
/// one-shot prompt, with the bounds of a usable clarification question
/// declared: the harness validates every final answer against it, so a
/// question that breaks them is corrected rather than delivered.
///
/// # Errors
/// Returns an error when the harness rejects the protocol schema.
pub(crate) fn output_schema(
    profile: ProtocolRequestProfile,
    session_turn_kind: Option<SessionTurnKind>,
) -> Result<OutputSchema, String> {
    let policy = SchemaRequiredPolicy::MinimumProtocolKeys;
    let schema = match session_turn_kind {
        Some(kind) => bounded_turn_output_schema(profile, kind, policy),
        None => bounded_protocol_output_schema(profile, policy),
    };

    OutputSchema::new(schema).map_err(failure("The harness rejected the protocol schema"))
}

/// Explicit output schema, tools, comparison base, and cost cap of one
/// harness turn or run.
pub(crate) struct RunOptions {
    bash: Option<BashConfig>,
    comparison_base: Option<ComparisonBase>,
    /// Cap the run's model requests draw from, if any.
    cost_cap: Option<HarnessCostCap>,
    /// Bounds of the experimental `delegate` tool, or `None` for a run
    /// that does not offer it.
    delegation: Option<Delegation>,
    output: OutputSchema,
    tools: ToolSet,
}

impl RunOptions {
    /// Builds the options for one turn answering in `output`: `read`
    /// always, plus `write` and `bash` in `sandbox` outside read-only mode,
    /// whose sandboxed commands also receive `tool_environment` and whose
    /// model may ask to run commands outside the sandbox when
    /// `unsandboxed_requests` is set.
    ///
    /// # Errors
    /// Returns an error when the `bash` policy is rejected.
    pub(crate) fn new(
        output: OutputSchema,
        permission_mode: PermissionMode,
        environment: &BTreeMap<String, String>,
        tool_environment: &ToolEnvironment,
        sandbox: &CommandSandbox,
        unsandboxed_requests: bool,
    ) -> Result<Self, String> {
        // Every mode is decided here, so a new one cannot get `bash`.
        match permission_mode {
            PermissionMode::ReadOnly | PermissionMode::ReadOnlyOffline => {
                return Ok(Self {
                    bash: None,
                    comparison_base: None,
                    cost_cap: None,
                    delegation: None,
                    output,
                    tools: ToolSet::empty().with_read(),
                });
            }
            PermissionMode::AutoEdit => {}
        }

        let bash = bash_config(
            environment,
            tool_environment,
            sandbox,
            BASH_TIMEOUT,
            BashConfig::DEFAULT_CAPTURE_BYTES,
        )?;

        Ok(Self {
            bash: Some(if unsandboxed_requests {
                bash.with_unsandboxed_requests()
            } else {
                bash
            }),
            comparison_base: None,
            cost_cap: None,
            delegation: None,
            output,
            tools: ToolSet::builtins(),
        })
    }

    /// Offers the experimental `delegate` tool with the harness's default
    /// bounds when `delegates`; otherwise leaves the options as they are.
    #[must_use]
    pub(crate) fn with_delegation(mut self, delegates: bool) -> Self {
        self.delegation = delegates.then(Delegation::new);

        self
    }

    /// Builds the options for a run answered in `output` from its prompt
    /// alone, which offers no tools.
    pub(crate) fn without_tools(output: OutputSchema) -> Self {
        Self {
            bash: None,
            comparison_base: None,
            cost_cap: None,
            delegation: None,
            output,
            tools: ToolSet::empty(),
        }
    }

    /// Pins the commit the run's `read` diffs compare against, or offers no
    /// comparison when `base` is `None`.
    #[must_use]
    pub(crate) fn with_comparison_base(mut self, base: Option<ComparisonBase>) -> Self {
        self.comparison_base = base;

        self
    }

    /// Draws the run's model requests from `cost_cap`, or from no cap for
    /// `None`.
    pub(crate) fn with_cost_cap(mut self, cost_cap: Option<&HarnessCostCap>) -> Self {
        self.cost_cap = cost_cap.cloned();

        self
    }

    /// Returns whether the run offers `bash`, which the native sandbox runs.
    pub(crate) fn offers_bash(&self) -> bool {
        self.bash.is_some()
    }

    /// Returns a run request for `input` with these options.
    pub(crate) fn request(self, input: impl Into<TurnInput>) -> RunRequest {
        let mut request = HarnessCostCap::apply(
            RunRequest::new(input).output(self.output).tools(self.tools),
            self.cost_cap.as_ref(),
        );
        if let Some(bash) = self.bash {
            request = request.bash(bash);
        }

        let request = match self.comparison_base {
            Some(base) => request.comparison_base(base),
            None => request,
        };

        match self.delegation {
            Some(delegation) => request.delegation(delegation),
            None => request,
        }
    }

    /// Registers additional host tool handlers on top of this run's `ToolSet`.
    ///
    /// # Errors
    /// Returns an error when any handler conflicts with an existing tool name.
    pub(crate) fn extend_tools(
        mut self,
        handlers: Vec<Arc<dyn ag_harness::tool::ToolHandler>>,
    ) -> Result<Self, String> {
        if handlers.is_empty() {
            return Ok(self);
        }
        let mut builder = self.tools.to_builder();
        for handler in handlers {
            builder = builder.handler(handler);
        }
        self.tools = builder
            .build()
            .map_err(|error| format!("Failed to register MCP tool handlers: {error}"))?;

        Ok(self)
    }
}

/// Configures `bash` in the native sandbox with `sandbox`'s grants, the
/// host environment minus provider variables, keeping essentials first
/// within the harness grant limits, and the turn's `tool_environment` in
/// place of host values of the same names, with each command's `timeout` and
/// `capture_bytes`. Host values of the variables the grants set, such as
/// `TMPDIR` and the tool caches, are not granted. A tool variable the
/// harness rejects, such as one past the shared environment size bound, is
/// skipped as a host variable would be, so a writer turn runs wherever a
/// chat turn does.
///
/// # Errors
/// Returns an error when the policy is rejected.
fn bash_config(
    environment: &BTreeMap<String, String>,
    tool_environment: &ToolEnvironment,
    sandbox: &CommandSandbox,
    timeout: Duration,
    capture_bytes: usize,
) -> Result<BashConfig, String> {
    let revision = if sandbox.shares_host_caches() {
        HOST_CACHE_POLICY_REVISION
    } else {
        BASH_POLICY_REVISION
    };
    let mut config = BashConfig::native(
        PathBuf::from(BASH_EXECUTABLE),
        revision.to_string(),
        timeout,
        capture_bytes,
    )
    .and_then(|config| sandbox.grant(config.with_host_information()))
    .map_err(failure("Invalid harness bash policy"))?;
    for (name, value) in bash_environment(environment) {
        if let Ok(granted) = config.clone().with_environment(name.clone(), value.clone()) {
            config = granted;
        }
    }
    // Reserved grants never take the place of a host variable, so a writer
    // turn keeps every host variable a chat turn gets.
    for (name, value) in tool_environment.iter() {
        if let Ok(reserved) = config
            .clone()
            .with_reserved_environment(name.to_string(), value.to_string())
        {
            config = reserved;
        }
    }

    Ok(config)
}

/// Orders granted variables: essentials first, then the rest by name,
/// without provider variables, credentials, or the directory provider
/// exchanges are recorded to, which commands have no use for.
fn bash_environment(environment: &BTreeMap<String, String>) -> Vec<(&String, &String)> {
    let is_granted = |name: &str| {
        !PROVIDER_ENVIRONMENT_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
            && !is_credential(name)
            && name != EXCHANGE_DIRECTORY_ENV
    };
    let priority = PRIORITY_ENVIRONMENT
        .iter()
        .filter_map(|name| environment.get_key_value(*name));
    let remaining = environment
        .iter()
        .filter(|(name, _)| !PRIORITY_ENVIRONMENT.contains(&name.as_str()));

    priority
        .chain(remaining)
        .filter(|(name, _)| is_granted(name))
        .collect()
}

/// Returns whether the variable `name` likely carries a credential, which
/// commands with network access could send anywhere: tokens, secrets, keys,
/// passwords, credentials, connection strings, and the OpenTelemetry
/// exporter's headers, plus every AWS, GitHub, and `GitLab` variable,
/// whatever their case.
fn is_credential(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    let (otlp_header_prefix, otlp_header_suffix) = OTLP_HEADER_AFFIXES;

    (name.starts_with(otlp_header_prefix) && name.ends_with(otlp_header_suffix))
        || CREDENTIAL_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
        || CREDENTIAL_SUFFIXES
            .iter()
            .any(|suffix| name.ends_with(suffix))
        || CREDENTIAL_WORDS.iter().any(|word| name.contains(word))
}

/// Validates the worktree with the first absolute `git` on `PATH`.
///
/// # Errors
/// Returns an error for an invalid worktree or when no usable Git exists.
pub(crate) fn repository(
    folder: &Path,
    environment: &BTreeMap<String, String>,
) -> Result<Repository, String> {
    let path = environment.get("PATH").map(OsStr::new);

    Repository::from_path_variable(folder, path).map_err(|error| match error {
        RepositoryError::GitExecutableNotOnPath => {
            "The harness needs a Git executable on PATH.".to_string()
        }
        error => format!("Invalid harness worktree: {error}"),
    })
}

/// Returns an error mapper that prefixes a harness failure with `context`.
pub(crate) fn failure<E: Display>(context: &'static str) -> impl FnOnce(E) -> String {
    move |error| format!("{context}: {error}")
}

/// Returns whether `session_id` names exactly one directory under the data
/// root, so it can never reach outside it.
fn is_single_path_component(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id != "."
        && session_id != ".."
        && !session_id.contains(['/', '\\', '\0'])
}

/// Maps Agentty's reasoning level to the harness reasoning effort.
fn reasoning_effort(reasoning_level: ReasoningLevel) -> ReasoningEffort {
    match reasoning_level {
        ReasoningLevel::Low => ReasoningEffort::Low,
        ReasoningLevel::Medium => ReasoningEffort::Medium,
        ReasoningLevel::High => ReasoningEffort::High,
        ReasoningLevel::XHigh => ReasoningEffort::XHigh,
        ReasoningLevel::Max => ReasoningEffort::Max,
    }
}

/// Adds the harness's OpenTelemetry span projection after `observer` when
/// the current execution span is recording. Its `execute_tool` spans repeat
/// the run identity the turn inherits, like other harnesses' tool spans.
fn traced(observer: impl LifecycleObserver + 'static) -> LifecycleObserverSet {
    let observers = LifecycleObserverSet::new(observer);
    if !Context::current().span().is_recording() {
        return observers;
    }

    observers.with_observer(
        LifecycleTraceObserver::new().with_tool_attributes(ag_telemetry::run_identity),
    )
}

/// Stand-in for a recorded model that only lets its session resume and switch
/// away.
struct ResumeOnlyModel {
    metadata: ModelMetadata,
}

#[async_trait]
impl Model for ResumeOnlyModel {
    fn metadata(&self) -> Option<ModelMetadata> {
        Some(self.metadata.clone())
    }

    async fn complete(&self, _request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        Err(ModelError::request(io::Error::other(
            "the recorded harness model can only resume its session",
        )))
    }
}

#[cfg(test)]
#[path = "config_test.rs"]
mod tests;

#[cfg(test)]
#[path = "config_server_log_test.rs"]
mod server_log_tests;
