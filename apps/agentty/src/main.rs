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
use ag_telemetry::otlp::{
    ExportFailure, ExportFailureNotice, ExportRoutes, OtlpError, OtlpExport, Service,
};
use ag_telemetry::{CaptureToolContent, Context, FutureExt as _, KeyValue, Outcome, Span};
use ag_worker::HarnessCostCap;
use agentty::analytics::Analytics;
use agentty::app::{App, AppError, platform_instance_name};
use agentty::domain::agent::AgentKind;
use agentty::domain::remote_url::parse_platform_url;
use agentty::infra::browser::RealBrowserClient;
use agentty::infra::db::{
    AppRepositories, DB_DIR, DB_FILE, Database, acquire_instance_lock,
    timestamp_source_from_environment as environment_timestamp_source,
};
use agentty::infra::home::agentty_home;
use agentty::infra::platform::{DEFAULT_PLATFORM_URL, HttpPlatformClient};
use agentty::infra::process_restart::{Exit, RestartCommand};
use agentty::runtime::auth::{self, LoginRequest};
use agentty::runtime::headless::{self, HeadlessRequest, QuestionPolicy};
use agentty::runtime::self_update;
use clap::builder::{PossibleValuesParser, TypedValueParser as _};
use clap::{Args, CommandFactory as _, Parser, Subcommand};
use tokio::sync::mpsc;

/// Longest wait for connections still in use when the database closes at
/// exit.
const DATABASE_CLOSE_TIMEOUT: Duration = Duration::from_secs(5);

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
        global = true,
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
            Some(Command::Auth(_) | Command::Itself(_)) | None => None,
        }
    }

    /// Builds the application a launch runs in `working_dir` with the data
    /// under `agentty_root`: it updates itself automatically only for the
    /// terminal UI without `--no-update`, and a headless run's Harness work
    /// draws from its cost cap.
    ///
    /// # Errors
    /// Returns the error that stopped the application's startup.
    async fn app(
        &self,
        agentty_root: PathBuf,
        working_dir: PathBuf,
        git_branch: Option<String>,
        db: Database,
    ) -> Result<App, AppError> {
        let auto_update = !self.no_update && self.headless_project().is_none();
        let cost_cap = self.harness_cost_cap();

        App::new(
            auto_update,
            agentty_root,
            working_dir,
            git_branch,
            db,
            cost_cap,
        )
        .await
    }

    /// Returns the cost cap of a headless run, which its Harness workers
    /// draw from, or `None` without one.
    fn harness_cost_cap(&self) -> Option<HarnessCostCap> {
        match &self.command {
            Some(Command::Run(args)) => args.max_cost_usd.clone(),
            Some(Command::Auth(_) | Command::Itself(_)) | None => None,
        }
    }
}

/// Commands that run instead of the terminal UI.
#[derive(Debug, Subcommand)]
enum Command {
    /// Signs in to the Agentty Platform.
    Auth(AuthArgs),
    /// Runs one session, on the native harness or an agent CLI, without the
    /// terminal UI and leaves it in review, for the terminal UI to open
    /// later.
    ///
    /// Exits 0 when the session reached review, 3 when a turn failed, 4 when
    /// a turn was cut off before it finished, 5 when the session asked a
    /// question the run did not answer, and 6 when `--max-cost-usd` stopped
    /// the run.
    Run(RunArgs),
    /// Manages this installation of Agentty.
    #[command(name = "self")]
    Itself(ItselfArgs),
}

/// Options of `agentty self`.
#[derive(Debug, Args)]
struct ItselfArgs {
    /// The action to run on this installation.
    #[command(subcommand)]
    command: ItselfCommand,
}

/// Actions of `agentty self`.
#[derive(Debug, Subcommand)]
enum ItselfCommand {
    /// Updates Agentty to the latest release through the installer that
    /// installed it, as the terminal UI does in the background.
    ///
    /// Says so when this release is already the latest; otherwise prints
    /// the old and new versions. Supports global `npm`, `bun`, and `pnpm`
    /// installs, the shell installer, `cargo` and `cargo-binstall`, Homebrew,
    /// and `npx`, which always runs the latest release.
    ///
    /// Exits 0 when Agentty was updated, is already the latest, or needs no
    /// install, 1 when the latest release could not be looked up, 2 when the
    /// arguments are invalid, 3 when this installation cannot be updated in
    /// place and needs a manual update, and 4 when its installer failed.
    Update,
}

/// Options of `agentty auth`.
#[derive(Debug, Args)]
struct AuthArgs {
    /// The sign-in action to run.
    #[command(subcommand)]
    command: AuthCommand,
}

/// Sign-in actions of `agentty auth`.
#[derive(Debug, Subcommand)]
enum AuthCommand {
    /// Signs in to the platform with a code you approve in a browser, as the
    /// `Platform` tab does, and saves the sign-in for the terminal UI.
    ///
    /// Prints the sign-in page and the code to approve, then waits for the
    /// approval until the code expires. A saved sign-in the platform still
    /// accepts is kept unless `--force` asks for a new one, which revokes
    /// the one it replaces. Needs the Agentty root to itself, so close the
    /// terminal UI first.
    ///
    /// Exits 0 when this computer is signed in, including an account on the
    /// platform's waitlist, 1 when the sign-in failed, could not be saved, or
    /// a saved sign-in could not be confirmed, or the Agentty root is in use, 2
    /// when the arguments are invalid, 3 when it was denied in the browser, and
    /// 4 when its code expired before it was approved.
    Login(LoginArgs),
    /// Signs out of the platform, as the `Platform` tab does: forgets the
    /// saved sign-in, then asks the platform to remove this Agentty's
    /// registration and revoke the token.
    ///
    /// The sign-in is removed from this computer first, so a platform that
    /// cannot be reached or refuses leaves it signed out all the same; the
    /// token may then stay valid on the platform until you revoke it from
    /// your account page there. Does nothing when not signed in. Needs the
    /// Agentty root to itself, so close the terminal UI first.
    ///
    /// Exits 0 when this computer is signed out, including when it was not
    /// signed in, 1 when the saved sign-in could not be removed, the Agentty
    /// root is in use, or the platform address or database could not be
    /// opened, 2 when the arguments are invalid, and 3 when it is signed out
    /// but the platform did not confirm revoking the token or removing this
    /// Agentty's registration.
    Logout,
}

/// Options of `agentty auth login`.
#[derive(Debug, Args)]
struct LoginArgs {
    /// Signs in again even when a saved sign-in is still accepted.
    #[arg(long)]
    force: bool,
    /// Opens the sign-in page in this computer's browser.
    #[arg(long)]
    open: bool,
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
    /// question's first option, but declines the question that asks to
    /// run a command outside the sandbox; `fail` stops at the first
    /// question.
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
    /// Stops the run once its harness model requests would cost more than
    /// this many US dollars, such as `0.50`; needs `--agent harness`.
    #[arg(long, value_name = "USD", value_parser = headless::parse_max_cost_usd)]
    max_cost_usd: Option<HarnessCostCap>,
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
    /// Rejects `--max-cost-usd` on an agent CLI: it reports what a turn cost
    /// only once the turn ended, so no cap could stop it on the way.
    ///
    /// # Errors
    /// Returns the usage error `agentty run` exits with.
    fn validate(&self) -> Result<(), clap::Error> {
        if self.max_cost_usd.is_none() || self.agent == AgentKind::Harness {
            return Ok(());
        }
        let mut command = Cli::command();
        command.build();
        let mut run = command.find_subcommand("run").cloned().unwrap_or(command);

        Err(run.error(
            clap::error::ErrorKind::ArgumentConflict,
            format!(
                "`--max-cost-usd` needs `--agent harness`: `{}` reports what a turn cost only \
                 once the turn ended, so the cap could not stop it",
                self.agent
            ),
        ))
    }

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
            cost_cap: self.max_cost_usd.clone(),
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
///
/// The command a restart runs is resolved first, at launch. A confirmed
/// restart replaces the process only after `application` returns, when its
/// async runtime, and every task and agent process group it owned, is gone.
fn main() -> ExitCode {
    ag_worker::dispatch_sandbox_helper().unwrap_or_else(|| {
        let restart_command = RestartCommand::capture();

        application().finish(&restart_command)
    })
}

/// Runs the `agentty` application runtime using the configured workspace and
/// database.
#[tokio::main]
async fn application() -> Exit {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let cli = Cli::parse();
    if let Some(Command::Run(args)) = &cli.command
        && let Err(error) = args.validate()
    {
        error.exit();
    }
    let result = match &cli.command {
        Some(Command::Auth(auth)) => match &auth.command {
            AuthCommand::Login(args) => run_login(args, &cli.platform_url).await,
            AuthCommand::Logout => run_logout(&cli.platform_url).await,
        }
        .map(Exit::Code),
        Some(Command::Run(args)) => run_headless(args.request(), args.json_out.clone(), cli)
            .await
            .map(Exit::Code),
        Some(Command::Itself(args)) => match args.command {
            ItselfCommand::Update => Ok(Exit::Code(ExitCode::from(
                self_update::update(&mut io::stdout(), &mut io::stderr()).await,
            ))),
        },
        None => run(cli, agentty::runtime::run).await,
    };

    result.unwrap_or_else(|error| {
        let _ = writeln!(io::stderr().lock(), "{error}");

        Exit::Code(ExitCode::FAILURE)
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

/// Signs in to the platform at `platform_url` for `agentty auth login`,
/// printing its steps to standard output, and returns the exit code of its
/// outcome.
///
/// The command holds the Agentty root while it runs, as the terminal UI
/// does, since it writes the sign-in the terminal UI reads.
///
/// # Errors
/// Returns an error when the Agentty root or its database cannot be
/// opened, or the sign-in failed or could not be saved.
async fn run_login(args: &LoginArgs, platform_url: &str) -> Result<ExitCode, AppError> {
    let client = HttpPlatformClient::new(platform_url)?;
    let (_instance_lock, repositories) = open_sign_in_root().await?;
    let client_name = platform_instance_name(&host_name());
    let request = LoginRequest {
        client_name: &client_name,
        force: args.force,
        open_browser: args.open,
        platform_url,
    };
    let code = auth::login(
        request,
        &client,
        &RealBrowserClient::new(),
        repositories.settings(),
        &mut io::stdout(),
        &mut io::stderr(),
    )
    .await?;

    Ok(ExitCode::from(code))
}

/// Signs out of the platform at `platform_url` for `agentty auth logout`,
/// printing its steps to standard output, and returns the exit code of its
/// outcome.
///
/// The command holds the Agentty root while it runs, as the terminal UI
/// does, since it removes the sign-in the terminal UI reads.
///
/// # Errors
/// Returns an error when the Agentty root or its database cannot be
/// opened, or the saved sign-in could not be removed.
async fn run_logout(platform_url: &str) -> Result<ExitCode, AppError> {
    let client = HttpPlatformClient::new(platform_url)?;
    let (_instance_lock, repositories) = open_sign_in_root().await?;
    let code = auth::logout(
        platform_url,
        &client,
        &repositories,
        &mut io::stdout(),
        &mut io::stderr(),
    )
    .await?;

    Ok(ExitCode::from(code))
}

/// Takes the Agentty root and opens its database for a command that reads
/// or writes the saved sign-in without the terminal UI. The root stays
/// taken until the returned file is dropped.
///
/// # Errors
/// Returns an error when another instance owns the root or the database
/// cannot be opened.
async fn open_sign_in_root() -> Result<(File, AppRepositories), AppError> {
    let home = agentty_home();
    let instance_lock = acquire_root(&home).await?;
    let (db, _) = open_database(&home).await?;

    Ok((instance_lock, AppRepositories::from(db)))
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
/// failures before export starts are not traced. Its phases are
/// `project.load`, `agents.detect`, `runs.recover`, `sessions.load`, and
/// `review_watch.resume`, and it ends once the `App` is assembled, before the
/// runtime loop.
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
    let database = db.clone();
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
    let export_routes = interactive_export_routes(telemetry.as_ref(), headless);
    // The terminal UI shows each failure in its status bar; a headless run
    // reports it on standard error, leaving its streamed output untouched.
    let mut export_failures = telemetry
        .as_ref()
        .map(|telemetry| telemetry.failures().subscribe());
    let failure_report = export_failures
        .take_if(|_| headless)
        .map(|failures| tokio::spawn(report_export_failures(failures, io::stderr())));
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
            let app = cli
                .app(agentty_root, working_dir, git_branch, db)
                .with_context(trace)
                .await;
            startup.finish(app.as_ref().map_or(Outcome::Failed, |_| Outcome::Completed));
            let mut app = app?;
            app.set_analytics(analytics.clone());
            if let Some(failures) = export_failures {
                app.show_export_failures(failures);
            }
            if let Some(routes) = &export_routes {
                app.show_export_routes(routes);
            }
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
    // The application has stopped its workers: close the database while the
    // instance lock is still held, so its log is flushed before the next
    // launch, including a restart, opens it.
    let _ = tokio::time::timeout(DATABASE_CLOSE_TIMEOUT, database.pool().close()).await;
    // A headless run ends right after its last answer, and the terminal
    // right after the user quits: keep the exchanges recorded until then.
    ag_worker::flush_exchange_recordings().await;
    if let Some(telemetry) = telemetry {
        let failures = telemetry.failures();
        telemetry.shutdown().await;
        // The subscription ends with the shutdown, so the report finishes
        // its lines for the final flush before the summary.
        if let Some(failure_report) = failure_report {
            let _ = failure_report.await;
        }
        if let Some(summary) = failures.summary() {
            let _ = writeln!(
                io::stderr().lock(),
                "OTLP export failed: {summary}; some traces, metrics, or usage events may be \
                 missing."
            );
        }
    }

    result
}

/// Returns the routes of `telemetry` for the terminal UI's status bar, which
/// warns only about signals that are not exported. A headless run instead
/// states once on standard error which signals go where, and gets `None`.
fn interactive_export_routes(
    telemetry: Option<&OtlpExport>,
    headless: bool,
) -> Option<ExportRoutes> {
    let routes = telemetry?.routes();
    if headless {
        let _ = writeln!(io::stderr().lock(), "{routes}");

        return None;
    }

    Some(routes.clone())
}

/// Writes one line to `output` for each export failure `failures` delivers,
/// as it happens: the first of each signal and reason. Returns when the
/// subscription ends after the export shut down.
async fn report_export_failures(
    mut failures: mpsc::Receiver<ExportFailure>,
    mut output: impl Write,
) {
    while let Some(failure) = failures.recv().await {
        let _ = writeln!(output, "{}", ExportFailureNotice::from(&failure));
    }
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
        let instance_lock = acquire_root(&home).await?;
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

        let (db, db_open) = open_database(&home).await?;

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

/// Acquires the instance lock of the Agentty root `home`, held until the
/// returned file is dropped.
///
/// # Errors
/// Returns an error when another instance owns the root or the lock cannot
/// be opened.
async fn acquire_root(home: &Path) -> Result<File, AppError> {
    acquire_instance_lock(home).await.map_err(|error| {
        let message = if error.kind() == io::ErrorKind::WouldBlock {
            "Another Agentty instance is already using this Agentty root. Close it before starting \
             another instance."
                .to_string()
        } else {
            format!("Failed to acquire the Agentty instance lock: {error}")
        };

        AppError::Workflow(message)
    })
}

/// Opens the migrated database of the Agentty root `home` and returns it
/// with the time the open took.
///
/// # Errors
/// Returns an error when the database cannot be opened or migrated.
async fn open_database(home: &Path) -> Result<(Database, Duration), AppError> {
    let db_path = home.join(DB_DIR).join(DB_FILE);
    let db_open_started = Instant::now();
    let db = Database::open_with_timestamp_source(&db_path, environment_timestamp_source()).await?;

    Ok((db, db_open_started.elapsed()))
}

#[cfg(test)]
#[path = "main_test.rs"]
mod tests;
