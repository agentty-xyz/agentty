//! Agentty command-line entry point and terminal runtime bootstrap.

use std::fs::{self, File};
use std::future::Future;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use ag_contracts::{Delegation, ReasoningLevel};
use ag_git::{GitClient, RealGitClient};
use ag_telemetry::otlp::{OtlpError, OtlpExport, Service};
use ag_telemetry::{CaptureToolContent, Context, FutureExt as _, KeyValue, Outcome, Span};
use agentty::analytics::Analytics;
use agentty::app::{App, AppError, platform_instance_name};
use agentty::domain::agent::AgentKind;
use agentty::domain::remote_url::parse_platform_url;
use agentty::infra::db::{
    AppRepositories, DB_DIR, DB_FILE, Database, acquire_instance_lock,
    timestamp_source_from_environment as environment_timestamp_source,
};
use agentty::infra::home::agentty_home;
use agentty::infra::platform::{DEFAULT_PLATFORM_URL, HttpPlatformClient};
use agentty::runtime::headless::{self, HeadlessRequest, QuestionPolicy};
use clap::builder::{PossibleValuesParser, TypedValueParser as _};
use clap::{Args, Parser, Subcommand};

/// Command-line options for launching Agentty.
#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    /// Runs a command instead of the terminal UI.
    #[command(subcommand)]
    command: Option<Command>,
    /// Disables `PostHog` usage telemetry; OTLP export to `--otlp-endpoint` is
    /// unaffected.
    #[arg(long, global = true)]
    disable_telemetry: bool,
    /// Disables automatic application updates.
    #[arg(long)]
    no_update: bool,
    /// Includes bounded tool commands and results, with common credentials
    /// redacted.
    #[arg(long, global = true, requires = "otlp_endpoint")]
    otlp_capture_content: bool,
    /// Exports traces using OTLP HTTP/protobuf to this complete traces URL.
    #[arg(long, global = true, value_name = "URL")]
    otlp_endpoint: Option<String>,
    /// Agentty Platform the Platform tab signs in to, which remote control
    /// runs through. Plain `http://` is accepted only for this computer.
    #[arg(
        long,
        value_name = "URL",
        default_value = DEFAULT_PLATFORM_URL,
        value_parser = parse_platform_url
    )]
    platform_url: String,
}

impl Cli {
    /// Returns the project a headless run works in, or `None` for the
    /// terminal UI.
    fn headless_project(&self) -> Option<&Path> {
        match &self.command {
            Some(Command::Run(args)) => Some(&args.project),
            None => None,
        }
    }
}

/// Commands that run instead of the terminal UI.
#[derive(Debug, Subcommand)]
enum Command {
    /// Runs one session, on the native harness or an agent CLI, without the
    /// terminal UI and leaves it in review, for the terminal UI to open
    /// later.
    ///
    /// Exits 0 when the session reached review, 3 when a turn failed, 4 when
    /// a turn was cut off before it finished, and 5 when the session asked a
    /// question the run did not answer.
    Run(RunArgs),
}

/// Options of `agentty run`.
#[derive(Debug, Args)]
struct RunArgs {
    /// Backend the session runs on: the native harness, or an agent CLI on
    /// `PATH`.
    #[arg(
        long,
        value_name = "KIND",
        default_value = "harness",
        value_parser = PossibleValuesParser::new(["harness", "claude", "codex", "antigravity"])
            .try_map(|kind| kind.parse::<AgentKind>())
    )]
    agent: AgentKind,
    /// How to answer clarification questions: `first` picks each
    /// question's first option, `fail` stops at the first question.
    #[arg(long, value_enum, value_name = "POLICY", default_value = "fail")]
    answer_questions: QuestionPolicy,
    /// Experimental: lets the session's turns hand questions about the
    /// repository to read-only helpers through a `delegate` tool. Only the
    /// native harness delegates.
    #[arg(long)]
    delegate: bool,
    /// Experimental: id of the model that answers delegated questions, a
    /// model of the same provider as `--model`; without it, the session's
    /// own model answers them.
    #[arg(long, value_name = "ID", requires = "delegate")]
    delegate_model: Option<String>,
    /// Reasoning effort of the session's turns.
    #[arg(long, value_name = "LEVEL")]
    effort: Option<ReasoningLevel>,
    /// Message sent after the previous turn reached review; repeatable.
    #[arg(long = "follow-up", value_name = "TEXT")]
    follow_ups: Vec<String>,
    /// Writes a JSON summary of the run to this file.
    #[arg(long, value_name = "FILE")]
    json_out: Option<PathBuf>,
    /// Id of a model the agent offers, such as `muse-spark-1.3`.
    #[arg(long, value_name = "ID")]
    model: String,
    /// Git checkout the session works in.
    #[arg(long, value_name = "PATH")]
    project: PathBuf,
    /// First message of the session.
    #[arg(
        long,
        value_name = "TEXT",
        required_unless_present = "prompt_file",
        conflicts_with = "prompt_file"
    )]
    prompt: Option<String>,
    /// Reads the first message from this file.
    #[arg(long, value_name = "FILE")]
    prompt_file: Option<PathBuf>,
}

impl RunArgs {
    /// Returns what the run sends, reading `--prompt-file` when given.
    ///
    /// # Errors
    /// Returns an error when `--delegate` is given for an agent CLI, which
    /// cannot delegate, or the prompt file cannot be read.
    fn request(&self) -> Result<HeadlessRequest, AppError> {
        let delegation = self.delegation()?;
        // Clap requires exactly one of `--prompt` and `--prompt-file`.
        let prompt = match &self.prompt_file {
            Some(path) => fs::read_to_string(path).map_err(|error| {
                AppError::Workflow(format!(
                    "Failed to read the prompt file `{}`: {error}",
                    path.display()
                ))
            })?,
            None => self.prompt.clone().unwrap_or_default(),
        };

        Ok(HeadlessRequest {
            agent: self.agent,
            answer_questions: self.answer_questions,
            delegation,
            effort: self.effort,
            follow_ups: self.follow_ups.clone(),
            model: self.model.clone(),
            prompt,
        })
    }

    /// Returns whether the run's turns delegate, as `--delegate` and
    /// `--delegate-model` ask; Clap accepts the model only with the flag.
    ///
    /// # Errors
    /// Returns an error when `--delegate` is given for an agent CLI: only
    /// the native harness runs the `delegate` tool, and ignoring the flag
    /// would report a run that never delegated as one that could.
    fn delegation(&self) -> Result<Delegation, AppError> {
        if !self.delegate {
            return Ok(Delegation::Off);
        }
        if self.agent != AgentKind::Harness {
            return Err(AppError::Workflow(format!(
                "`--delegate` needs the native harness: the `{}` agent CLI cannot delegate. Drop \
                 the flag or use `--agent harness`.",
                self.agent
            )));
        }

        Ok(Delegation::On {
            model: self.delegate_model.clone(),
        })
    }
}

/// Runs the native sandbox helper when a Harness turn started this
/// executable as one, before any runtime or thread exists; otherwise runs
/// the `agentty` application.
fn main() -> ExitCode {
    ag_worker::dispatch_sandbox_helper().unwrap_or_else(application)
}

/// Runs the `agentty` application runtime using the configured workspace and
/// database.
#[tokio::main]
async fn application() -> ExitCode {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cli = Cli::parse();
    let result = match &cli.command {
        Some(Command::Run(args)) => run_headless(args.request(), args.json_out.clone(), cli).await,
        None => run(cli, agentty::runtime::run)
            .await
            .and(Ok(ExitCode::SUCCESS)),
    };

    result.unwrap_or_else(|error| {
        let _ = writeln!(io::stderr().lock(), "{error}");

        ExitCode::FAILURE
    })
}

/// Runs `request` headlessly, streaming its session to standard output,
/// writes its summary to `json_out` when given, and returns the exit code of
/// its outcome.
///
/// # Errors
/// Returns an error when the request could not be built, the run failed
/// before its session settled, or the summary could not be written.
async fn run_headless(
    request: Result<HeadlessRequest, AppError>,
    json_out: Option<PathBuf>,
    cli: Cli,
) -> Result<ExitCode, AppError> {
    let request = request?;
    let report = run(cli, async |app: &mut App| {
        headless::run(app, request, &mut io::stdout()).await
    })
    .await?;
    if let Some(path) = json_out {
        // The summary holds only strings, numbers, and JSON values, which
        // always serialize.
        let json = serde_json::to_vec_pretty(&report).unwrap_or_default();
        tokio::fs::write(&path, json).await.map_err(|error| {
            AppError::Workflow(format!(
                "Failed to write the run summary to `{}`: {error}",
                path.display()
            ))
        })?;
    }

    Ok(ExitCode::from(report.exit_code))
}

/// Builds startup dependencies, then launches the `agentty` runtime.
///
/// # Errors
/// Returns an error if database startup, app construction, or runtime
/// execution fails.
async fn run<Output>(
    cli: Cli,
    runtime: impl for<'a> AsyncFnOnce(&'a mut App) -> Result<Output, AppError>,
) -> Result<Output, AppError> {
    if let Some(endpoint) = cli.otlp_endpoint.as_deref() {
        OtlpExport::validate(endpoint).map_err(otlp_startup_error)?;
    }
    let context = Context::current().with_value(CaptureToolContent(cli.otlp_capture_content));

    run_application(cli, runtime).with_context(context).await
}

/// Returns this computer's name, which the platform shows for this
/// Agentty, or an empty name when the system reports none.
fn host_name() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

/// Reports an OTLP setup failure using its bounded, credential-free message.
fn otlp_startup_error(error: OtlpError) -> AppError {
    AppError::Workflow(error.to_string())
}

async fn run_with_analytics<Output>(
    application: impl Future<Output = Result<Output, AppError>>,
    analytics: Option<&Analytics>,
) -> Result<Output, AppError> {
    let launch = async {
        if let Some(analytics) = analytics {
            analytics.record_launch().await;
        }
    };
    tokio::pin!(application);
    tokio::pin!(launch);
    let mut launch_completed = false;
    let result = tokio::select! {
        result = &mut application => result,
        () = &mut launch => {
            launch_completed = true;
            application.await
        }
    };

    let _ = tokio::time::timeout(Duration::from_millis(200), async {
        let finish_launch = async {
            if !launch_completed {
                launch.await;
            }
        };
        let report_failure = async {
            if let Err(error) = &result
                && let Some(analytics) = analytics
            {
                analytics.record_failure(error).await;
            }
        };
        tokio::join!(finish_launch, report_failure);
    })
    .await;

    result
}

/// Opens the Agentty root, then starts OTLP export after the database so its
/// resource carries the stored installation ID, and flushes it after the
/// runtime ends.
///
/// One independent `app.startup` trace covers startup through application
/// assembly, failing when assembly fails; the runtime runs outside it. Export
/// only starts after the database opens, so the root is backdated to the
/// launch and records the database open time as `agentty.db.open_ms`;
/// failures before export starts are not traced.
///
/// A headless run works in its `--project` instead of the launch directory,
/// and neither updates the application nor connects to the platform.
async fn run_application<Output>(
    cli: Cli,
    runtime: impl for<'a> AsyncFnOnce(&'a mut App) -> Result<Output, AppError>,
) -> Result<Output, AppError> {
    let launch_started = SystemTime::now();
    let headless = cli.headless_project().is_some();
    let Launch {
        agentty_root,
        db,
        db_open,
        git_branch,
        instance_lock: _instance_lock,
        working_dir,
    } = Launch::open(cli.headless_project()).await?;
    // Debug builds, including tests, never report to the public project.
    let reports_to_posthog = cfg!(not(debug_assertions)) && !cli.disable_telemetry;
    let installation_id = if reports_to_posthog || cli.otlp_endpoint.is_some() {
        Some(Analytics::installation_id(&AppRepositories::from(db.clone())).await)
    } else {
        None
    };
    let posthog = installation_id
        .as_deref()
        .filter(|_| reports_to_posthog)
        .and_then(Analytics::posthog);
    let telemetry = OtlpExport::start_with_events(
        cli.otlp_endpoint.as_deref(),
        Service {
            name: "agentty",
            user_id: installation_id,
            version: env!("CARGO_PKG_VERSION"),
        },
    )
    .await
    .map_err(otlp_startup_error)?;
    if let Some(telemetry) = &telemetry {
        telemetry.install();
    }
    let startup = Span::root_at(
        "app.startup",
        vec![KeyValue::new(
            "agentty.db.open_ms",
            i64::try_from(db_open.as_millis()).unwrap_or(i64::MAX),
        )],
        launch_started,
    );
    let trace = startup.context();
    let analytics = Analytics::mirror(posthog, telemetry.as_ref().and_then(OtlpExport::event_log));

    let result = run_with_analytics(
        Box::pin(async {
            let auto_update = !cli.no_update && !headless;
            let app = App::new(auto_update, agentty_root, working_dir, git_branch, db)
                .with_context(trace)
                .await;
            startup.finish(app.as_ref().map_or(Outcome::Failed, |_| Outcome::Completed));
            let mut app = app?;
            app.set_analytics(analytics.clone());
            if !headless {
                let client = HttpPlatformClient::new(&cli.platform_url)?;
                app.enable_platform(
                    Arc::new(client),
                    cli.platform_url,
                    platform_instance_name(&host_name()),
                )
                .await;
            }

            runtime(&mut app).await
        }),
        analytics.as_ref(),
    )
    .await;
    if let Some(telemetry) = telemetry {
        let warnings = telemetry.shutdown().await;
        if warnings > 0 {
            let _ = writeln!(
                io::stderr().lock(),
                "OTLP export reported {warnings} warnings or failures; some traces or usage \
                 events may be missing."
            );
        }
    }

    result
}

/// Startup state acquired before the application is assembled.
struct Launch {
    /// Agentty's data directory, resolved once for the whole launch.
    agentty_root: PathBuf,
    db: Database,
    /// Time spent opening and migrating the database.
    db_open: Duration,
    git_branch: Option<String>,
    /// Held until the application stops; see [`acquire_instance_lock`].
    instance_lock: File,
    working_dir: PathBuf,
}

impl Launch {
    /// Acquires the instance lock, resolves the repository of `project`, or
    /// of the launch directory without one, and opens the migrated database,
    /// timing the database open.
    ///
    /// # Errors
    /// Returns an error when another instance owns the Agentty root, the
    /// lock or database cannot be opened, or `project` does not exist.
    async fn open(project: Option<&Path>) -> Result<Self, AppError> {
        let home = agentty_home();
        let instance_lock = acquire_instance_lock(&home).await.map_err(|error| {
            let message = if error.kind() == io::ErrorKind::WouldBlock {
                "Another Agentty instance is already using this Agentty root. Close it before \
                 starting another instance."
                    .to_string()
            } else {
                format!("Failed to acquire the Agentty instance lock: {error}")
            };

            AppError::Workflow(message)
        })?;
        let working_dir = match project {
            Some(project) => project.canonicalize().map_err(|error| {
                AppError::Workflow(format!(
                    "Failed to open the project `{}`: {error}",
                    project.display()
                ))
            })?,
            None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
        };
        let git_client = RealGitClient;
        let working_dir = git_client
            .find_git_repo_root(working_dir.clone())
            .await
            .unwrap_or(working_dir);
        let git_branch = git_client.detect_git_info(working_dir.clone()).await;

        let db_path = home.join(DB_DIR).join(DB_FILE);
        let db_open_started = Instant::now();
        let db =
            Database::open_with_timestamp_source(&db_path, environment_timestamp_source()).await?;
        let db_open = db_open_started.elapsed();

        Ok(Self {
            agentty_root: home,
            db,
            db_open,
            git_branch,
            instance_lock,
            working_dir,
        })
    }
}

#[cfg(test)]
#[path = "main_test.rs"]
mod tests;
