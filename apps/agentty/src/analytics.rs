//! Usage events recorded in the local OTLP event log.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, IsTerminal as _};
use std::path::Path;

use ag_telemetry::otlp::EventLog;
use serde_json::Value;
use uuid::Uuid;

use crate::app::AppError;
use crate::domain::agent::{AgentModel, AgentSelection, AgentSelectionMetadata, ServedModel};
use crate::domain::setting::SettingName;
use crate::infra::db::AppRepositories;
use crate::infra::install_receipt::ShellInstallReceipt;

/// Environment variables that mark a CI run. Most providers, including
/// GitHub Actions, GitLab CI/CD, `CircleCI`, Buildkite, and Bitbucket
/// Pipelines, set `CI`; the others identify GitHub Actions explicitly and the
/// Azure Pipelines, Jenkins, and AWS `CodeBuild` runners that do not.
const CI_ENVIRONMENT_VARIABLES: [&str; 5] = [
    "CI",
    "GITHUB_ACTIONS",
    "TF_BUILD",
    "JENKINS_URL",
    "CODEBUILD_BUILD_ID",
];

/// Records usage events in the event log of the collector the user named with
/// `--otlp-endpoint`.
#[derive(Clone)]
pub struct Analytics {
    environment: LaunchEnvironment,
    event_log: EventLog,
    install_method: InstallMethod,
}

/// Bounded creation types reported without session or project identifiers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionType {
    /// Independent session with an eagerly prepared worktree.
    Regular,
    /// Session whose worktree is prepared on first send.
    Draft,
    /// Independent session copied from an existing conversation.
    Fork,
}

impl SessionType {
    fn as_str(self) -> &'static str {
        match self {
            Self::Regular => "regular",
            Self::Draft => "draft",
            Self::Fork => "fork",
        }
    }
}

/// Completed execution outcomes reported without turn contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TurnOutcome {
    /// The turn and its post-processing completed successfully.
    Finished,
    /// The running turn was stopped by the user.
    Interrupted,
}

impl TurnOutcome {
    fn event_name(self) -> &'static str {
        match self {
            Self::Finished => "agentty_turn_finish",
            Self::Interrupted => "agentty_turn_interrupt",
        }
    }
}

/// Bounded turn settings reported with every turn event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TurnSelection {
    /// Provider and model captured when the turn was queued.
    pub agent: AgentSelection,
}

impl TurnSelection {
    fn properties(self) -> [(&'static str, &'static str); 2] {
        [
            ("agent", self.agent.kind().name()),
            ("model", reported_model(self.agent)),
        ]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum InstallMethod {
    Npm,
    Sh,
    Cargo,
    Unknown,
}

impl InstallMethod {
    fn detect() -> Self {
        let executable = std::env::current_exe().ok();
        let receipt = ShellInstallReceipt::host_path();

        executable.as_deref().map_or(Self::Unknown, |path| {
            Self::from_paths(path, receipt.as_deref())
        })
    }

    fn from_paths(executable: &Path, receipt: Option<&Path>) -> Self {
        if executable.ends_with("node_modules/.bin_real/agentty")
            && executable.ancestors().nth(3).and_then(Path::file_name)
                == Some(OsStr::new("agentty"))
        {
            return Self::Npm;
        }

        if receipt.is_some_and(|path| Self::matches_shell_receipt(executable, path)) {
            return Self::Sh;
        }

        if Self::matches_cargo_install(executable) {
            return Self::Cargo;
        }

        Self::Unknown
    }

    fn matches_shell_receipt(executable: &Path, receipt: &Path) -> bool {
        fs::read(receipt).is_ok_and(|contents| {
            ShellInstallReceipt::for_running_build(&contents, executable, |path| {
                fs::canonicalize(path).ok()
            })
            .is_some()
        })
    }

    fn matches_cargo_install(executable: &Path) -> bool {
        if executable.file_name() != Some(OsStr::new("agentty")) {
            return false;
        }
        let Some(root) = executable
            .parent()
            .filter(|parent| parent.file_name() == Some(OsStr::new("bin")))
            .and_then(Path::parent)
        else {
            return false;
        };
        let Ok(contents) = fs::read(root.join(".crates2.json")) else {
            return false;
        };
        let Ok(data) = serde_json::from_slice::<Value>(&contents) else {
            return false;
        };
        let Some(installs) = data["installs"].as_object() else {
            return false;
        };
        let prefix = format!("agentty {} (", env!("CARGO_PKG_VERSION"));

        installs.iter().any(|(package, metadata)| {
            package.starts_with(&prefix)
                && metadata["bins"]
                    .as_array()
                    .is_some_and(|bins| bins.iter().any(|bin| bin == "agentty"))
        })
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Npm => "npm",
            Self::Sh => "sh",
            Self::Cargo => "cargo",
            Self::Unknown => "unknown",
        }
    }
}

/// Launch facts that separate automated runs from people at a terminal.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LaunchEnvironment {
    ci: bool,
    interactive: bool,
}

impl LaunchEnvironment {
    fn detect() -> Self {
        Self::from_signals(
            io::stdin().is_terminal() && io::stdout().is_terminal(),
            |name| std::env::var_os(name),
        )
    }

    /// Builds the facts from whether stdin and stdout are both terminals and
    /// an environment lookup. A CI variable counts when it is set to a value
    /// other than empty, `0`, or `false`.
    fn from_signals(interactive: bool, variable: impl Fn(&str) -> Option<OsString>) -> Self {
        let ci = CI_ENVIRONMENT_VARIABLES.iter().any(|name| {
            variable(name).is_some_and(|value| {
                !(value.is_empty() || value == "0" || value.eq_ignore_ascii_case("false"))
            })
        });

        Self { ci, interactive }
    }

    fn properties(self) -> [(&'static str, &'static str); 2] {
        [
            ("ci", Self::flag(self.ci)),
            ("interactive", Self::flag(self.interactive)),
        ]
    }

    fn flag(value: bool) -> &'static str {
        if value { "true" } else { "false" }
    }
}

impl Analytics {
    /// Builds a recorder that writes to `event_log`.
    pub fn new(event_log: EventLog) -> Self {
        Self {
            environment: LaunchEnvironment::detect(),
            event_log,
            install_method: InstallMethod::detect(),
        }
    }

    /// Returns the random installation ID, creating and saving it on first
    /// use. A failed save leaves the new ID in use for this launch only.
    /// OTLP export carries it as its `user.id` resource attribute.
    pub async fn installation_id(repositories: &AppRepositories) -> String {
        let settings = repositories.settings();
        let stored_id = settings
            .get_setting(SettingName::TelemetryInstallationId)
            .await
            .ok()
            .flatten()
            .filter(|stored_id| !stored_id.is_empty());
        if let Some(stored_id) = stored_id {
            return stored_id;
        }

        let installation_id = Uuid::new_v4().to_string();
        let _ = settings
            .upsert_setting(SettingName::TelemetryInstallationId, &installation_id)
            .await;

        installation_id
    }

    /// Records one application launch attempt with whether it runs in CI and
    /// at an interactive terminal.
    pub fn record_launch(&self) {
        self.record("agentty_launch", &self.environment.properties());
    }

    /// Records a newly reserved session's creation type, provider, and model.
    pub fn record_session_start(&self, session_type: SessionType, agent: AgentSelection) {
        self.record(
            "agentty_session_start",
            &[
                ("session_type", session_type.as_str()),
                ("agent", agent.kind().name()),
                ("model", reported_model(agent)),
            ],
        );
    }

    /// Records an accepted first or follow-up message without its contents,
    /// including the provider and model it runs with.
    pub fn record_turn_start(&self, turn: TurnSelection) {
        self.record("agentty_turn_start", &turn.properties());
    }

    /// Records a successful or user-interrupted turn with its queued selection.
    pub fn record_turn_end(&self, turn: TurnSelection, outcome: TurnOutcome) {
        self.record(outcome.event_name(), &turn.properties());
    }

    /// Records a launch-ending failure using only its bounded category and
    /// stage plus the launch environment, never its message.
    pub fn record_failure(&self, error: &AppError) {
        let (category, stage) = Self::failure_classification(error);
        let [ci, interactive] = self.environment.properties();

        self.record(
            "agentty_failure",
            &[
                ("failure_category", category),
                ("stage", stage),
                ci,
                interactive,
            ],
        );
    }

    fn record(&self, name: &'static str, event_properties: &[(&'static str, &'static str)]) {
        let mut properties = vec![
            ("app_source", "cli"),
            ("app_version", env!("CARGO_PKG_VERSION")),
            ("install_method", self.install_method.as_str()),
        ];
        properties.extend_from_slice(event_properties);

        self.event_log.emit(name, &properties);
    }

    /// Returns the fixed category and stage for each error kind.
    ///
    /// The stage is `startup` until the terminal UI is prepared, and
    /// `runtime` afterward. Only the running terminal UI can end a launch
    /// after startup, so every other kind comes from building the
    /// application.
    fn failure_classification(error: &AppError) -> (&'static str, &'static str) {
        match error {
            AppError::Session(_) => ("session", "startup"),
            AppError::Db(_) => ("database", "startup"),
            AppError::Git(_) => ("git", "startup"),
            AppError::OneShot(_) => ("one_shot", "startup"),
            AppError::NoAgentAvailable => ("no_agent", "startup"),
            AppError::TerminalSetup(_) => ("terminal", "startup"),
            AppError::Terminal(_) => ("terminal", "runtime"),
            AppError::Workflow(_) => ("workflow", "startup"),
        }
    }
}

/// Returns the model id reported in events. A local server names its models
/// freely, so served models report only their bounded `openai-compatible`
/// family.
fn reported_model(agent: AgentSelection) -> &'static str {
    match agent.model() {
        AgentModel::OpenAiCompatible(_) => ServedModel::CONFIGURED.id(),
        model => model.as_str(),
    }
}

#[cfg(test)]
#[path = "analytics_test.rs"]
mod tests;
