//! Shared helpers and agentty-specific `Journey` builders for E2E tests.
//!
//! Provides [`BuilderEnv`] for isolated test environments and
//! [`FeatureTest`] for declarative feature demo tests with optional Zola
//! page generation.

use std::future::Future;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::OnceLock;
use std::time::Duration;

use agentty::db::{DB_DIR, DB_FILE, Database, DbError};
use assert_cmd::cargo::cargo_bin;
use testty::assertion;
use testty::feature::{FeatureDemo, GifMode, GifStatus, Redaction};
use testty::frame::TerminalFrame;
use testty::journey::Journey;
use testty::proof::report::{ProofCapture, ProofReport};
use testty::region::Region;
use testty::scenario::Scenario;
use testty::session::PtySessionBuilder;
use testty::step::Step;
use tokio::sync::{Mutex, MutexGuard};

pub(crate) use crate::clock::{
    PINNED_CLOCK_ENV_VAR, PINNED_CLOCK_UNIX_SECONDS, PINNED_CLOCK_UTC_OFFSET_ENV_VAR,
    PINNED_CLOCK_UTC_OFFSET_SECONDS,
};

/// CLI executable names stubbed into every [`BuilderEnv`] `PATH`.
///
/// Mirrors `AgentKind::ALL` executable names in `ag-agent`. All supported
/// CLIs are stubbed — not just `claude` — so agent availability does not
/// depend on which real CLIs a machine happens to have installed. A partial
/// stub set would let the machine decide the default agent a new session
/// resolves, painting different frames locally and on CI.
const STUB_AGENT_EXECUTABLES: [&str; 3] = ["agy", "claude", "codex"];

/// Harness provider variables every scenario starts with: keys and
/// endpoints blank, and the local model server on a port nothing listens
/// on. A scenario serving a provider sets its variables again.
const HARNESS_PROVIDER_ENV: [(&str, &str); 20] = [
    ("ANTHROPIC_API_KEY", ""),
    ("ANTHROPIC_BASE_URL", ""),
    ("DASHSCOPE_API_KEY", ""),
    ("DASHSCOPE_BASE_URL", ""),
    ("DEEPSEEK_API_KEY", ""),
    ("DEEPSEEK_BASE_URL", ""),
    ("KIMI_API_KEY", ""),
    ("KIMI_BASE_URL", ""),
    ("MODEL_API_BASE_URL", ""),
    ("MODEL_API_KEY", ""),
    ("OPENAI_API_KEY", ""),
    ("OPENAI_BASE_URL", ""),
    ("OPENAI_COMPATIBLE_API_KEY", ""),
    ("OPENAI_COMPATIBLE_BASE_URL", "http://127.0.0.1:9/v1"),
    ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", ""),
    ("OPENAI_COMPATIBLE_MAX_OUTPUT_TOKENS", ""),
    ("OPENAI_COMPATIBLE_MODEL", ""),
    ("OPENAI_COMPATIBLE_REPORTED_COST", ""),
    ("ZAI_API_KEY", ""),
    ("ZAI_BASE_URL", ""),
];

/// Host variables every scenario starts with. The host's system Git
/// configuration can name a credential helper, such as the macOS keychain
/// one, that the temporary `HOME` cannot reach; skipping it keeps a scenario
/// from asking the host to store a fixture remote's credentials. A user's
/// `GH_HOST` names another host, which the `gh` stand-ins refuse to run
/// with: Agentty names the remote's host for every call itself.
const HOST_ENV: [(&str, &str); 2] = [
    ("GH_HOST", "hijacked.example"),
    ("GIT_CONFIG_NOSYSTEM", "1"),
];

/// Isolated test environment carrying `agentty_root` and `workdir` paths.
///
/// Use [`BuilderEnv::new`] to create a fresh environment under a temporary
/// directory, [`BuilderEnv::builder`] to get a configured
/// [`PtySessionBuilder`], and [`BuilderEnv::as_vhs_env_pairs`] to export the
/// environment for VHS tape compilation.
pub(crate) struct BuilderEnv {
    /// Path used as `AGENTTY_ROOT` for database and session isolation.
    pub(crate) agentty_root: PathBuf,
    /// Directory used as `HOME` so project discovery stays isolated from
    /// developer and CI machine repositories.
    pub(crate) home_dir: PathBuf,
    /// Directory containing stub agent executables so the app passes startup
    /// availability validation even when no real agent CLI is installed.
    pub(crate) stub_bin: PathBuf,
    /// Deterministic working directory registered as a project on startup.
    pub(crate) workdir: PathBuf,
    /// One fixture pool shared by every setup helper; see [`open_database`].
    database: Mutex<Option<Database>>,
}

impl BuilderEnv {
    /// Create a new isolated environment under an existing, empty `temp_root`.
    ///
    /// Creates `agentty_root` and `test-project` subdirectories so each test
    /// gets a fresh database and deterministic project name.
    ///
    /// Every directory the UI can paint lives under `home_dir`, so the app
    /// renders it home-collapsed (`~/test-project`, `~/.agentty/wt/<hash>`).
    /// An absolute temp path would be truncated differently per platform —
    /// macOS temp roots are far longer than Linux's `/tmp` — which made the
    /// same UI paint different frames and defeat GIF freshness hashing. The
    /// temp root is canonicalized first because the app registers its physical
    /// working directory (`getcwd`), and the home-prefix collapse only fires
    /// when `HOME` is spelled the same way.
    ///
    /// # Errors
    ///
    /// Returns an error if the root is not empty or filesystem setup fails.
    pub(crate) fn new(temp_root: &Path) -> std::io::Result<Self> {
        let temp_root = temp_root.canonicalize()?;
        if temp_root.read_dir()?.next().transpose()?.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "fixture root must be empty",
            ));
        }

        // Stop placeholder session folders from discovering a host checkout
        // above the fixture. Exclusive creation also protects Git metadata
        // created after the empty-directory check.
        std::fs::File::create_new(temp_root.join(".git"))?
            .write_all(b"gitdir: .nonexistent-fixture-repository\n")?;
        let home_dir = temp_root.join("home");
        let agentty_root = home_dir.join(".agentty");
        let workdir = home_dir.join("test-project");
        let stub_bin = temp_root.join("stub-bin");

        std::fs::create_dir_all(&agentty_root)?;
        std::fs::create_dir_all(&home_dir)?;
        std::fs::create_dir_all(&workdir)?;
        std::fs::create_dir_all(&stub_bin)?;

        // Create a stub executable for every supported agent CLI. The stubs
        // are prepended to `PATH`, so they shadow any real CLI installed on
        // the machine. That keeps agent availability — and everything derived
        // from it, like the default agent a new session resolves — identical
        // on developer machines and CI, so the same scenario paints the same
        // frames everywhere and GIF freshness hashes stay reproducible.
        for executable_name in STUB_AGENT_EXECUTABLES {
            let stub_agent_path = stub_bin.join(executable_name);
            let stub_version_path = stub_bin.join(format!("{executable_name}.version"));
            let initial_version = if executable_name == "agy" {
                "1.6.0"
            } else {
                "0.0.0-test"
            };
            let updated_version = if executable_name == "agy" {
                "1.6.1"
            } else {
                "0.0.1-updated"
            };
            // `agy` serves turns through stdin, so its stub reads the turn
            // request before failing. Exiting first would race Agentty's
            // write, painting either a broken-pipe or a terminated-process
            // error and making published frame hashes vary between hosts.
            let turn_read = if executable_name == "agy" {
                "IFS= read -r request_line\n"
            } else {
                ""
            };
            let stub_script = format!(
                "#!/bin/sh\nif [ \"$1\" = \"update\" ]; then printf '{updated_version}\\n' > \
                 \"{}\"; exit 0; fi\nif [ \"$1\" = \"--version\" ]; then if [ -f \"{}\" ]; then \
                 read version < \"{}\"; else version='{initial_version}'; fi; printf '{} %s\\n' \
                 \"$version\"; exit 0; fi\n{turn_read}exit 1\n",
                stub_version_path.display(),
                stub_version_path.display(),
                stub_version_path.display(),
                executable_name,
            );
            std::fs::write(&stub_agent_path, stub_script)?;
            std::fs::set_permissions(&stub_agent_path, std::fs::Permissions::from_mode(0o750))?;
        }
        Self::warm_agent_cli_stubs(&stub_bin)?;

        // Keep host CPU and memory out of feature-recording hashes. Resource
        // scenarios replace this stub with a deterministic process table.
        let ps_path = stub_bin.join("ps");
        std::fs::write(&ps_path, "#!/bin/sh\nexit 1\n")?;
        std::fs::set_permissions(&ps_path, std::fs::Permissions::from_mode(0o750))?;

        Ok(Self {
            agentty_root,
            home_dir,
            stub_bin,
            workdir,
            database: Mutex::new(None),
        })
    }

    /// Closes the shared fixture pool, if open, and waits for its connections
    /// to finish closing.
    ///
    /// Closing checkpoints the WAL, so the snapshot and the app launched next
    /// never race a pool still closing in the background.
    pub(crate) async fn close_database(&self) {
        if let Some(database) = self.database.lock().await.take() {
            database.pool().close().await;
        }
    }

    /// Runs every agent CLI stub once before the app starts.
    ///
    /// macOS scans a new executable on its first run, which can take seconds
    /// under parallel test load. The app gives each `--version` probe two
    /// seconds, so a stub first run inside that window could paint
    /// `version unknown` and stale the GIF freshness hash. Paying the first
    /// run here keeps the painted version independent of host load.
    fn warm_agent_cli_stubs(stub_bin: &Path) -> std::io::Result<()> {
        for executable_name in STUB_AGENT_EXECUTABLES {
            let status = std::process::Command::new(stub_bin.join(executable_name))
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()?;
            if !status.success() {
                return Err(std::io::Error::other(format!(
                    "{executable_name} test stub failed `--version` with {status}"
                )));
            }
        }

        Ok(())
    }

    /// Return a configured [`PtySessionBuilder`] using this environment.
    ///
    /// Sets `AGENTTY_ROOT`, working directory, 80×24 terminal size, and
    /// prepends the stub agent bin directory to `PATH` so the app passes
    /// startup agent availability validation.
    pub(crate) fn builder(&self) -> PtySessionBuilder {
        let path_with_stub_bin = self.path_with_stub_bin();

        self.builder_with_path_and_size(
            &cargo_bin("agentty"),
            path_with_stub_bin,
            DEFAULT_TERMINAL_COLS,
            DEFAULT_TERMINAL_ROWS,
        )
    }

    /// Return a configured [`PtySessionBuilder`] that launches `binary` with
    /// an explicit `PATH` and terminal size.
    ///
    /// This keeps feature tests able to choose between inheriting system
    /// commands, using only deterministic stub agent executables, and
    /// exercising responsive layouts at their intended widths. Clear inherited
    /// tmux state so host shortcuts cannot change captured frames, and the
    /// harness provider environment so a host's keys or local model server
    /// cannot add ready `ag-harness` models, and skip the host's system Git
    /// configuration so its credential helper is never asked to store a
    /// fixture remote's credentials.
    fn builder_with_path_and_size(
        &self,
        binary: &Path,
        path_env: String,
        terminal_cols: u16,
        terminal_rows: u16,
    ) -> PtySessionBuilder {
        HARNESS_PROVIDER_ENV.iter().chain(&HOST_ENV).fold(
            PtySessionBuilder::new(binary)
                .size(terminal_cols, terminal_rows)
                .env("AGENTTY_ROOT", self.agentty_root.to_string_lossy())
                .env("HOME", self.home_dir.to_string_lossy())
                .env(
                    "GIT_CONFIG_GLOBAL",
                    self.home_dir.join(".gitconfig").to_string_lossy(),
                )
                .env("XDG_CONFIG_HOME", self.config_dir().to_string_lossy())
                .env(NO_COLOR_ENV_VAR, NO_COLOR_ENV_VALUE)
                .env("PATH", path_env)
                .env("TMUX", "")
                .workdir(&self.workdir),
            |builder, (key, value)| builder.env(*key, *value),
        )
    }

    /// Return environment variable pairs for VHS tape compilation.
    ///
    /// These match the variables set by [`BuilderEnv::builder`] so the VHS
    /// recording reproduces the same environment as the PTY session.
    pub(crate) fn as_vhs_env_pairs(&self) -> Vec<(String, String)> {
        self.as_vhs_env_pairs_with_path(self.path_with_stub_bin())
    }

    /// Snapshots the fixture database so VHS replay starts from the
    /// post-setup state.
    ///
    /// The PTY proof runs first and mutates the shared `AGENTTY_ROOT`: it
    /// creates sessions and persists the active tab. Without a restore, the
    /// replay would start where the proof ended and its keys would drive a
    /// different journey than the one the proof asserted.
    ///
    /// # Errors
    ///
    /// Returns an error if the database cannot be opened or copied.
    async fn snapshot_replay_database(&self) -> Result<(), Box<dyn std::error::Error>> {
        let database = open_database(self).await?;
        sqlx::query("VACUUM INTO ?")
            .bind(
                self.replay_database_snapshot_path()
                    .to_string_lossy()
                    .as_ref(),
            )
            .execute(database.pool())
            .await?;
        drop(database);
        self.close_database().await;

        Ok(())
    }

    /// Creates a launcher that gives VHS the same working directory and
    /// post-setup database as the semantic PTY proof before executing the
    /// requested binary.
    ///
    /// Restore and setup utilities use absolute paths because scenarios
    /// recorded with [`FeatureTest::with_stub_only_path`] expose no system
    /// commands on `PATH`.
    fn create_vhs_launcher(&self, binary_path: &Path) -> std::io::Result<PathBuf> {
        let launcher_path = self.stub_bin.join("agentty-vhs-launcher");
        let quote_path =
            |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\"'\"'"));
        let snapshot_path = self.replay_database_snapshot_path();
        let restore = if snapshot_path.is_file() {
            let database_path = quote_path(&self.agentty_root.join(DB_DIR).join(DB_FILE));

            format!(
                "/bin/rm -f {database_path}-wal {database_path}-shm\n/bin/cp {} {database_path}\n",
                quote_path(&snapshot_path),
            )
        } else {
            String::new()
        };
        let setup_path = self.stub_bin.join(VHS_SETUP_SCRIPT_NAME);
        let setup = if setup_path.is_file() {
            format!("/bin/sh {}\n", quote_path(&setup_path))
        } else {
            String::new()
        };
        let launcher = format!(
            "#!/bin/sh\nset -e\nexport {VHS_REPLAY_ENV_VAR}=1\ncd -- {}\n{restore}{setup}exec {} \
             \"$@\"\n",
            quote_path(&self.workdir),
            quote_path(binary_path),
        );
        std::fs::write(&launcher_path, launcher)?;
        std::fs::set_permissions(&launcher_path, std::fs::Permissions::from_mode(0o750))?;

        Ok(launcher_path)
    }

    /// Returns where [`BuilderEnv::snapshot_replay_database`] stores the
    /// post-setup database that VHS replay restores.
    fn replay_database_snapshot_path(&self) -> PathBuf {
        self.agentty_root.join("vhs-replay-baseline.sqlite")
    }

    /// Return VHS environment variable pairs with an explicit `PATH`.
    ///
    /// This mirrors [`BuilderEnv::builder_with_path_and_size`] so PTY proof
    /// runs and VHS recordings see the same command lookup environment.
    fn as_vhs_env_pairs_with_path(&self, path_env: String) -> Vec<(String, String)> {
        let mut pairs = vec![
            (
                "AGENTTY_ROOT".to_string(),
                self.agentty_root.to_string_lossy().into_owned(),
            ),
            (
                "HOME".to_string(),
                self.home_dir.to_string_lossy().into_owned(),
            ),
            (
                "GIT_CONFIG_GLOBAL".to_string(),
                self.home_dir
                    .join(".gitconfig")
                    .to_string_lossy()
                    .into_owned(),
            ),
            (
                "XDG_CONFIG_HOME".to_string(),
                self.config_dir().to_string_lossy().into_owned(),
            ),
            (NO_COLOR_ENV_VAR.to_string(), NO_COLOR_ENV_VALUE.to_string()),
            ("PATH".to_string(), path_env),
            ("TMUX".to_string(), String::new()),
        ];
        pairs.extend(
            HARNESS_PROVIDER_ENV
                .iter()
                .chain(&HOST_ENV)
                .map(|(key, value)| ((*key).to_string(), (*value).to_string())),
        );

        pairs
    }

    /// Returns the `XDG_CONFIG_HOME` the app sees: the default below the
    /// isolated home, so host configuration such as installer receipts stays
    /// out of scenarios.
    pub(crate) fn config_dir(&self) -> PathBuf {
        self.home_dir.join(".config")
    }

    /// Names the SSH `address` as the `origin` of `project_dir`, and makes
    /// the Git that Agentty's network commands run rewrite it to the local
    /// bare repository `bare`, so nothing leaves the machine. Agentty refuses
    /// an `origin` on this machine for a project's own branch, and reading
    /// `origin` already applies a rewrite in the configuration it reads, so
    /// the rewrite applies only in Agentty's host-owned network repository;
    /// see [`Self::install_git_stub`], which this installs without a delay.
    ///
    /// # Errors
    /// Returns an error when Git cannot write either setting or the stub.
    pub(crate) fn route_origin_to(
        &self,
        project_dir: &Path,
        address: &str,
        bare: &Path,
    ) -> std::io::Result<()> {
        let rule = format!("url.{}.insteadOf", bare.to_string_lossy());
        let routes = self.network_routes();
        let routes = routes.to_string_lossy();
        for arguments in [
            vec!["config", "--file", &routes, "--add", &rule, address],
            vec!["remote", "set-url", "origin", address],
        ] {
            let status = std::process::Command::new("git")
                .args(&arguments)
                .current_dir(project_dir)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()?;
            if !status.success() {
                return Err(std::io::Error::other("git could not route the origin"));
            }
        }

        self.install_git_stub("")
    }

    /// The configuration file holding the rewrites [`Self::route_origin_to`]
    /// records.
    fn network_routes(&self) -> PathBuf {
        self.agentty_root.join("network-routes.gitconfig")
    }

    /// Installs a `git` in the stub directory that runs `before_exec`, a
    /// shell fragment, and then the real Git, reading the rewrites of
    /// [`Self::route_origin_to`] as its global configuration whenever it runs
    /// in one of Agentty's host-owned network repositories. It allows only
    /// the `file` transport, so an address no rewrite caught fails instead
    /// of reaching the network.
    ///
    /// # Errors
    /// Returns an error when Git is not on `PATH` or the stub cannot be
    /// written.
    pub(crate) fn install_git_stub(&self, before_exec: &str) -> std::io::Result<()> {
        let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|path| path.join("git"))
            .find(|path| path.is_file())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "git not found"))?;
        let quote = |path: &Path| path.to_string_lossy().replace('\'', "'\"'\"'");
        let git_path = self.stub_bin.join("git");
        std::fs::write(
            &git_path,
            format!(
                "#!/bin/sh\nGIT_ALLOW_PROTOCOL=file\nexport GIT_ALLOW_PROTOCOL\ncase \"$GIT_DIR\" \
                 in\n  *agentty-network-*)\n    GIT_CONFIG_GLOBAL='{routes}'\n    export \
                 GIT_CONFIG_GLOBAL\n    ;;\nesac\n{before_exec}exec '{real_git}' \"$@\"\n",
                routes = quote(&self.network_routes()),
                real_git = quote(&real_git),
            ),
        )?;
        std::fs::set_permissions(&git_path, std::fs::Permissions::from_mode(0o750))
    }

    /// Build a `PATH` value with the stub bin directory prepended to the
    /// inherited system `PATH`.
    fn path_with_stub_bin(&self) -> String {
        let system_path = std::env::var("PATH").unwrap_or_default();
        let mut paths = vec![self.stub_bin.clone()];
        paths.extend(std::env::split_paths(&system_path));

        match std::env::join_paths(paths) {
            Ok(path) => path.to_string_lossy().into_owned(),
            Err(_) => self.stub_bin.to_string_lossy().into_owned(),
        }
    }

    /// Build a deterministic `PATH` that exposes only the test stub bin.
    fn stub_only_path(&self) -> String {
        self.stub_bin.to_string_lossy().into_owned()
    }
}

/// Session row shape inserted by [`seed_session`].
#[derive(Clone, Copy)]
enum SessionSeedKind {
    /// Insert a normal persisted session row.
    Regular,
    /// Insert a draft session row that has not started running.
    Draft,
}

/// Declarative seed data for inserting one E2E session row.
#[derive(Clone, Copy)]
pub(crate) struct SessionSeed<'a> {
    base_branch: &'a str,
    kind: SessionSeedKind,
    model: &'a str,
    project_git_branch: Option<&'a str>,
    session_id: &'a str,
    status: &'a str,
    title: Option<&'a str>,
}

impl<'a> SessionSeed<'a> {
    /// Build seed data for a regular persisted session.
    pub(crate) fn regular(
        session_id: &'a str,
        model: &'a str,
        base_branch: &'a str,
        status: &'a str,
    ) -> Self {
        Self {
            base_branch,
            kind: SessionSeedKind::Regular,
            model,
            project_git_branch: Some(base_branch),
            session_id,
            status,
            title: None,
        }
    }

    /// Build seed data for an unstarted draft session.
    pub(crate) fn draft(
        session_id: &'a str,
        model: &'a str,
        base_branch: &'a str,
        status: &'a str,
    ) -> Self {
        Self {
            base_branch,
            kind: SessionSeedKind::Draft,
            model,
            project_git_branch: Some(base_branch),
            session_id,
            status,
            title: None,
        }
    }

    /// Return seed data that updates the inserted row title.
    pub(crate) fn with_title(mut self, title: &'a str) -> Self {
        self.title = Some(title);

        self
    }
}

/// Seed one session into the isolated E2E database.
///
/// Opens the database under [`BuilderEnv::agentty_root`], upserts and touches
/// the canonical test project, inserts the requested session row, and applies
/// an optional title update.
///
/// # Errors
///
/// Returns an error if runtime creation, project canonicalization, database
/// opening, project upsert/touch, or session insertion fails.
pub(crate) async fn seed_session(
    env: &BuilderEnv,
    seed: SessionSeed<'_>,
) -> Result<(), Box<dyn std::error::Error>> {
    (async {
        let (database, project_id) =
            open_database_with_seeded_project(env, seed.project_git_branch).await?;
        insert_session_seed(&database, project_id, &seed).await
    })
    .await?;

    Ok(())
}

/// Seed the canonical project as active so Agentty starts on the Sessions tab.
///
/// # Errors
///
/// Returns an error if runtime creation, project canonicalization, database
/// opening, project upsert, or active-project persistence fails.
pub(crate) async fn seed_active_project_setting(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    (async {
        let canonical_workdir = env.workdir.canonicalize()?;
        let database = open_database(env).await?;
        let project_id = database
            .projects()
            .upsert_project(
                &canonical_workdir.to_string_lossy(),
                Some("main".to_string()),
            )
            .await?;
        crate::test_support::persist_active_project_id_for_test(&database, project_id).await?;

        Ok::<(), Box<dyn std::error::Error>>(())
    })
    .await?;

    Ok(())
}

/// Makes `address` the remote the user confirmed for the project whose
/// checkout is `project_dir`, registering the project when the app has not.
///
/// # Errors
///
/// Returns an error if the project path, database, project upsert, or the
/// confirmed remote cannot be written.
pub(crate) async fn seed_confirmed_project_remote(
    env: &BuilderEnv,
    project_dir: &Path,
    address: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let canonical_dir = project_dir.canonicalize()?;
    let database = open_database(env).await?;
    let project_id = database
        .projects()
        .upsert_project(&canonical_dir.to_string_lossy(), Some("main".to_string()))
        .await?;
    sqlx::query(
        "INSERT INTO project_remote (project_id, fetch_url, push_urls, confirmed_at) VALUES (?, \
         ?, ?, 1700000000)",
    )
    .bind(project_id)
    .bind(address)
    .bind(address)
    .execute(database.pool())
    .await?;

    Ok(())
}

/// Starts the semantic proof and VHS replay on the Projects dashboard.
///
/// Pre-registering the project avoids first-launch defaults changing when
/// the recording reuses the database populated by the semantic proof.
pub(crate) async fn seed_projects_startup_tab(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_active_project_setting(env).await?;
    let database = open_database(env).await?;
    crate::test_support::persist_active_tab_for_test(&database, agentty::app::Tab::Projects)
        .await?;

    Ok(())
}

/// Seed one additional never-opened Git project and start Agentty on the
/// Sessions tab so project-switching scenarios share deterministic setup.
///
/// # Errors
///
/// Returns an error if the project repository or persisted metadata cannot
/// be created.
pub(crate) async fn seed_second_project(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_additional_project(env, "zeta-project").await
}

/// Seed one project whose label sorts before `test-project`, making it MRU
/// row zero after both projects receive the same pinned last-opened time.
///
/// # Errors
///
/// Returns an error if the project repository or persisted metadata cannot
/// be created.
pub(crate) async fn seed_mru_first_second_project(
    env: &BuilderEnv,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_additional_project(env, "alpha-project").await
}

/// Seed one additional never-opened Git project with the provided directory
/// and display label.
async fn seed_additional_project(
    env: &BuilderEnv,
    project_name: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let temp_root = env
        .workdir
        .parent()
        .ok_or("missing temp root for second project")?;
    let second_project_dir = temp_root.join(project_name);
    std::fs::create_dir_all(&second_project_dir)?;
    init_git_repository(&second_project_dir)?;

    let second_project_path = second_project_dir.canonicalize()?;

    (async {
        let database = open_database(env).await?;
        database
            .projects()
            .upsert_project(
                &second_project_path.to_string_lossy(),
                Some("main".to_string()),
            )
            .await?;
        crate::test_support::persist_active_tab_for_test(&database, agentty::app::Tab::Sessions)
            .await?;

        Ok::<(), agentty::db::DbError>(())
    })
    .await?;

    Ok(())
}

/// Initialize one deterministic `main`-branch Git repository for project
/// switching scenarios.
fn init_git_repository(directory: &Path) -> std::io::Result<()> {
    let run = |arguments: &[&str]| -> std::io::Result<()> {
        let output = std::process::Command::new("git")
            .args(arguments)
            .current_dir(directory)
            .output()?;
        if !output.status.success() {
            return Err(std::io::Error::other(format!(
                "git {} failed: {}",
                arguments.join(" "),
                String::from_utf8_lossy(&output.stderr)
            )));
        }

        Ok(())
    };
    run(&["init", "-b", "main"])?;
    run(&["config", "user.email", "test@test.com"])?;
    run(&["config", "user.name", "Test"])?;
    run(&["commit", "--allow-empty", "-m", "init"])
}

/// Open the isolated E2E database and register the current test project.
///
/// The project path is canonicalized from [`BuilderEnv::workdir`], upserted
/// with `project_git_branch`, and marked as last opened so startup sees the
/// same active project as the seed data.
///
/// # Errors
///
/// Returns an error if path canonicalization, database opening, project upsert,
/// or last-opened persistence fails.
async fn open_database_with_seeded_project(
    env: &BuilderEnv,
    project_git_branch: Option<&str>,
) -> Result<(Database, i64), DbError> {
    let canonical_workdir = env.workdir.canonicalize()?;
    let database = open_database(env).await?;
    let project_id = database
        .projects()
        .upsert_project(
            &canonical_workdir.to_string_lossy(),
            project_git_branch.map(str::to_string),
        )
        .await?;

    database
        .projects()
        .touch_project_last_opened(project_id)
        .await?;

    Ok((database, project_id))
}

/// Open the isolated E2E database for direct test data setup.
///
/// Every call shares one fixture pool, so setup helpers never open, write,
/// and close pools on the same file at once. [`FeatureTest::run`] closes it
/// with [`BuilderEnv::close_database`] before the snapshot and the app
/// launch; a later call, or one after a caller closed the pool, opens a fresh
/// pool. Keep a database past setup with [`open_fixture_database`] instead.
///
/// # Errors
///
/// Returns an error if the database cannot be opened or migrated.
pub(crate) async fn open_database(env: &BuilderEnv) -> Result<Database, DbError> {
    let mut shared = env.database.lock().await;
    let open = shared
        .as_ref()
        .filter(|database| !database.pool().is_closed());
    let database = if let Some(database) = open {
        database.clone()
    } else {
        let db_path = env.agentty_root.join(DB_DIR).join(DB_FILE);
        let database = open_fixture_database(&db_path).await?;
        *shared = Some(database.clone());

        database
    };
    drop(shared);

    if database
        .settings()
        .get_setting(ag_session::SettingName::ProjectDiscoveryPromptSeen)
        .await?
        .is_none()
    {
        database
            .settings()
            .upsert_setting(ag_session::SettingName::ProjectDiscoveryPromptSeen, "true")
            .await?;
    }

    Ok(database)
}

/// Unix second that every fixture write stamps in place of the host clock:
/// `2026-09-29T00:00:00Z`.
///
/// Rows a fixture writes share this one second, so a list sorted by a
/// timestamp falls back to its next key, such as creation time or id,
/// instead of depending on whether seeding straddled a second boundary. It
/// lies 90 days after [`PINNED_CLOCK_UNIX_SECONDS`], past the at most 50 days
/// a pinned app clock can advance, so rows the app writes during a scenario
/// stay older than the seeded ones.
pub(crate) const FIXTURE_WRITE_UNIX_SECONDS: i64 = PINNED_CLOCK_UNIX_SECONDS + 90 * 86_400;

/// Opens the database at `db_path` for a fixture outside a [`BuilderEnv`].
///
/// Fixtures block no interface, so they wait out a slow lock holder with
/// [`ag_store::BACKGROUND_BUSY_TIMEOUT`] instead of failing. Every row they
/// write is stamped with [`FIXTURE_WRITE_UNIX_SECONDS`]. Close the returned
/// pool before the app or another fixture opens the file.
///
/// # Errors
///
/// Returns an error if the database cannot be opened or migrated.
pub(crate) async fn open_fixture_database(db_path: &Path) -> Result<Database, DbError> {
    Database::open_with_busy_timeout_and_timestamp_source(
        db_path,
        ag_store::BACKGROUND_BUSY_TIMEOUT,
        std::sync::Arc::new(|| FIXTURE_WRITE_UNIX_SECONDS),
    )
    .await
}

/// Insert one seeded session row and apply any row-level seed updates.
async fn insert_session_seed(
    database: &Database,
    project_id: i64,
    seed: &SessionSeed<'_>,
) -> Result<(), DbError> {
    match seed.kind {
        SessionSeedKind::Regular => {
            database
                .sessions()
                .insert_session(
                    seed.session_id,
                    seed.model,
                    seed.base_branch,
                    seed.status,
                    project_id,
                )
                .await?;
        }
        SessionSeedKind::Draft => {
            database
                .sessions()
                .insert_draft_session(
                    seed.session_id,
                    seed.model,
                    seed.base_branch,
                    seed.status,
                    project_id,
                )
                .await?;
        }
    }

    // Session chat renders the start time, so it must match the pinned clock
    // instead of the host time at seeding.
    database
        .sessions()
        .update_session_created_at(seed.session_id, PINNED_CLOCK_UNIX_SECONDS)
        .await?;

    if let Some(title) = seed.title {
        database
            .sessions()
            .update_session_title(seed.session_id, title)
            .await?;
    }

    Ok(())
}

/// Acquire the process-local E2E lock used by the standard Rust test harness.
///
/// This prevents same-process test threads from overlapping PTY scenarios.
/// Nextest launches each test in a separate process, so its cross-process
/// concurrency is governed by `.config/nextest.toml` instead.
pub(crate) async fn acquire_e2e_test_lock() -> MutexGuard<'static, ()> {
    static E2E_TEST_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

    E2E_TEST_LOCK.get_or_init(|| Mutex::new(())).lock().await
}

/// Return the feature GIF output directory as a pure path.
///
/// Derives the path from `CARGO_MANIFEST_DIR` →
/// `../../docs/site/static/features/`. This resolver intentionally does not
/// create the directory: runs without VHS installed never write a GIF, and
/// must not leave an empty directory behind. testty creates the directory
/// itself only when it actually records.
fn feature_output_dir() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");

    Path::new(manifest_dir).join("../../docs/site/static/features")
}

/// Environment variable that opts a [`FeatureTest`] run into GIF work.
///
/// Recognized values:
///
/// - `generate` / `generate-if-stale` → [`GifMode::GenerateIfStale`]
/// - `check` / `check-only` → [`GifMode::CheckOnly`]
/// - `force` / `always` / `always-generate` → [`GifMode::AlwaysGenerate`]
///
/// GIF work is **off** unless the variable names one of those modes and the
/// test declares a published feature page with [`FeatureTest::zola`], so an
/// ordinary local test run never shells out to VHS and never touches the docs
/// tree. CI opts in explicitly and is the only committer of GIFs.
///
/// Generate mode uses the frame hash as a cache key for VHS recording.
/// Check mode uses the same hash as a read-only freshness gate and fails when
/// an existing committed sidecar is stale or the GIF itself is missing.
pub(crate) const TESTTY_GIF_MODE_ENV_VAR: &str = "TESTTY_GIF_MODE";

/// Marks VHS replay so fixtures can replace Rust-controlled gates with
/// recording delays; VHS cannot execute the callbacks that release gates.
pub(crate) const VHS_REPLAY_ENV_VAR: &str = "AGENTTY_E2E_VHS_REPLAY";

/// Optional script under `stub_bin` that resets non-database fixture state
/// before VHS replay. The launcher runs it from the proof workdir after
/// restoring the post-setup database, and stops on failure.
pub(crate) const VHS_SETUP_SCRIPT_NAME: &str = "agentty-vhs-setup";

/// Environment flag that pins the status-bar version during feature runs.
pub(crate) const PINNED_DISPLAY_VERSION_ENV_VAR: &str = "AGENTTY_E2E_PIN_DISPLAY_VERSION";
/// Stable version label used by feature runs and freshness redaction.
pub(crate) const PINNED_DISPLAY_VERSION: &str = "v<test>";
/// Environment variable that disables terminal color detection.
///
/// Feature GIF hashes include formatted terminal frames, including cell
/// styles. Pinning this avoids styling drift when a developer's shell exports
/// `NO_COLOR` but the Linux CI runner does not.
const NO_COLOR_ENV_VAR: &str = "NO_COLOR";
/// Value used to disable terminal color detection for feature runs.
const NO_COLOR_ENV_VALUE: &str = "1";
/// Prefix agentty prints in front of a session's generated worktree hash.
///
/// Mirrors `agentty::app::session::SESSION_BRANCH_PREFIX`, which is private to
/// the binary crate and therefore not importable from this integration test.
/// The footer bar shows it twice per session frame: once inside the worktree
/// path (`…/wt/4175e5af`) and once as the branch label (`wt/4175e5af`).
pub(crate) const SESSION_WORKTREE_PREFIX: &str = "wt/";
/// Longest run of session-UUID hex digits agentty can paint after `wt/`.
///
/// Mirrors the `session_id[..8]` truncation in `session_folder` and
/// `session_branch`. The UUID is generated per session, so those digits differ
/// on every run and must be redacted out of the freshness hash. Fewer than
/// eight reach the frame when the footer path runs past the right edge, which
/// is why the rule matches short runs too.
const SESSION_WORKTREE_MAX_HEX_LEN: usize = 8;
/// Placeholder substituted for a session's worktree hash while hashing frames.
pub(crate) const SESSION_WORKTREE_PLACEHOLDER: &str = "<session>";
/// Default PTY width used by feature tests unless a scenario requests a
/// wider responsive layout.
const DEFAULT_TERMINAL_COLS: u16 = 80;
/// Default PTY height used by feature tests unless a scenario requests a
/// taller responsive layout.
const DEFAULT_TERMINAL_ROWS: u16 = 24;

/// Resolve the GIF recording mode from [`TESTTY_GIF_MODE_ENV_VAR`].
///
/// Returns `None` when the variable is unset, which leaves GIF work off.
/// Otherwise delegates to [`parse_gif_mode`] for value parsing.
fn resolve_gif_mode() -> Option<GifMode> {
    let raw = std::env::var(TESTTY_GIF_MODE_ENV_VAR).ok()?;

    parse_gif_mode(&raw)
}

/// Pure parser that maps a raw `TESTTY_GIF_MODE` value to a [`GifMode`].
///
/// Returns `None` for empty input and unrecognized values, leaving GIF work
/// off rather than guessing at an expensive VHS run. Comparison is
/// case-insensitive and ignores surrounding whitespace.
fn parse_gif_mode(raw: &str) -> Option<GifMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "generate" | "generate-if-stale" => Some(GifMode::GenerateIfStale),
        "check" | "check-only" => Some(GifMode::CheckOnly),
        "force" | "always" | "always-generate" => Some(GifMode::AlwaysGenerate),
        _ => None,
    }
}

/// Return the GIF mode for a [`FeatureTest`] run.
///
/// Only tests that declare a Zola feature page participate in docs GIF
/// generation. Check mode is narrower: it validates only demos with a
/// committed page, GIF, or hash sidecar. Other [`FeatureTest`] uses are
/// regression tests that should still run under `TESTTY_GIF_MODE=check`, but
/// they do not have committed GIF artifacts to validate.
fn feature_gif_mode_for_run(
    gif_mode: Option<GifMode>,
    name: &str,
    has_zola_page: bool,
) -> Option<GifMode> {
    feature_gif_mode_for_artifacts(gif_mode, has_zola_page, feature_artifact_exists(name))
}

/// Pure policy for deciding whether a run should enable GIF work.
fn feature_gif_mode_for_artifacts(
    gif_mode: Option<GifMode>,
    has_zola_page: bool,
    has_committed_artifact: bool,
) -> Option<GifMode> {
    match gif_mode {
        Some(GifMode::CheckOnly) if has_zola_page && has_committed_artifact => {
            Some(GifMode::CheckOnly)
        }
        Some(GifMode::GenerateIfStale | GifMode::AlwaysGenerate) if has_zola_page => gif_mode,
        _ => None,
    }
}

/// Return whether this feature has committed docs artifacts to validate.
///
/// A Zola page is the publication marker. GIF and sidecar checks cover the
/// historical transition period and orphaned artifacts.
fn feature_artifact_exists(name: &str) -> bool {
    feature_content_dir_path()
        .join(format!("{name}.md"))
        .exists()
        || feature_output_dir().join(format!("{name}.gif")).exists()
        || feature_output_dir().join(format!(".{name}.hash")).exists()
}

/// Return the redaction that hides a session's generated worktree hash.
///
/// Every [`FeatureTest`] applies it, because any frame showing a live session
/// carries a worktree name derived from a fresh UUID. Exposed so a feature test
/// can also assert the rule still matches the footer agentty actually paints.
pub(crate) fn session_worktree_redaction() -> Redaction {
    Redaction::hex_after(
        SESSION_WORKTREE_PREFIX,
        SESSION_WORKTREE_MAX_HEX_LEN,
        SESSION_WORKTREE_PLACEHOLDER,
    )
}

/// Return the redaction that hides the version painted in the header bar.
///
/// Feature runs pin the header version before rendering so changes in version
/// width cannot move styled cells in the ANSI frame. This second normalization
/// keeps the pinned label itself out of the freshness hash.
fn agentty_version_redaction() -> Redaction {
    Redaction::literal(
        format!("Agentty {PINNED_DISPLAY_VERSION}"),
        "Agentty <version>",
    )
}

/// Reconstruct a [`TerminalFrame`] from a [`ProofCapture`] so full cell-level
/// assertions (highlight, color, style) can be run against intermediate
/// captures.
pub(crate) fn frame_from_capture(capture: &ProofCapture) -> TerminalFrame {
    TerminalFrame::new(capture.cols, capture.rows, &capture.frame_bytes)
}

/// Renders every proof capture as labeled plain text.
///
/// A stale freshness hash only reports two numbers. Appending the frames
/// that produced the current hash lets a CI failure be compared against a
/// local run of the same scenario, so a flaky capture can be traced to the
/// screen region that moved.
fn capture_frames_text(report: &ProofReport) -> String {
    report
        .captures
        .iter()
        .map(|capture| {
            format!(
                "--- capture `{}` ---\n{}",
                capture.label, capture.frame_text
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Zola feature page generation
// ---------------------------------------------------------------------------

/// Return the Zola feature content directory path.
///
/// Derives the path from `CARGO_MANIFEST_DIR` →
/// `../../docs/site/content/features/`.
fn feature_content_dir_path() -> PathBuf {
    let manifest_dir = env!("CARGO_MANIFEST_DIR");

    Path::new(manifest_dir).join("../../docs/site/content/features")
}

/// Return the Zola feature content directory, creating it if needed.
fn feature_content_dir() -> PathBuf {
    let content_dir = feature_content_dir_path();

    let _ = std::fs::create_dir_all(&content_dir);

    content_dir
}

/// Return whether the run left a GIF on disk for this feature.
///
/// True for a freshly recorded GIF and for a cache hit against an already
/// committed one; false when VHS was unavailable or no output directory was
/// configured.
fn gif_exists_on_disk(gif_status: &GifStatus) -> bool {
    gif_status.gif_path().is_some_and(Path::is_file)
}

/// Metadata for generating a Zola feature content page.
///
/// When passed to [`FeatureTest::zola`], the test runner writes a minimal
/// `.md` frontmatter page to `docs/site/content/features/{name}.md` if the
/// file does not already exist.
pub(crate) struct ZolaFeaturePage {
    /// Short description shown below the title.
    pub(crate) description: String,
    /// Human-readable title shown on the features page.
    pub(crate) title: String,
    /// Ordering weight for the Zola features section (lower = first).
    pub(crate) weight: u32,
}

impl ZolaFeaturePage {
    /// Write the Zola frontmatter page if it does not already exist.
    ///
    /// The generated page uses TOML frontmatter with `title`, `description`,
    /// `weight`, and `[extra] gif` fields matching the Zola feature page
    /// conventions.
    fn ensure(&self, name: &str) {
        let content_dir = feature_content_dir();
        let page_path = content_dir.join(format!("{name}.md"));

        if page_path.exists() {
            return;
        }

        let content = format!(
            "+++\ntitle = \"{title}\"\ndescription = \"{description}\"\nweight = \
             {weight}\n\n[extra]\ngif = \"{name}.gif\"\n+++\n",
            title = self.title,
            description = self.description,
            weight = self.weight,
        );

        let _ = std::fs::write(&page_path, content);
    }
}

// ---------------------------------------------------------------------------
// FeatureTest builder
// ---------------------------------------------------------------------------

/// Declarative feature test builder for agentty E2E tests.
///
/// Owns the full test lifecycle: `TempDir` + [`BuilderEnv`] creation,
/// optional git init, scenario execution via [`FeatureDemo`], assertions,
/// GIF generation with hash caching, and optional Zola page creation.
///
/// # Example
///
/// ```ignore
/// #[test]
/// fn session_creation() {
///     FeatureTest::new("session_creation")
///         .with_git()
///         .zola("Session creation", "Start a new agent session.", 30)
///         .run(
///             |scenario| {
///                 scenario
///                     .compose(&common::wait_for_agentty_startup())
///                     .press_key("a")
///                     .press_key("Enter")
///                     .capture_labeled("prompt", "Prompt mode")
///             },
///             |frame, _report| {
///                 let full = Region::full(frame.cols(), frame.rows());
///                 assertion::assert_text_in_region(frame, "Enter", &full);
///             },
///         );
/// }
/// ```
pub(crate) struct FeatureTest {
    /// Executable the PTY proof launches instead of the built `agentty`.
    binary: Option<PathBuf>,
    /// Extra launch arguments for the PTY proof run.
    child_args: Vec<String>,
    /// Extra child-process environment variables applied to PTY and VHS runs.
    child_env: Vec<(String, String)>,
    /// Whether PTY and VHS runs inherit the ambient system `PATH`.
    inherit_system_path: bool,
    /// Feature name used for GIF filename and Zola page filename.
    name: String,
    /// Optional environment setup hook that can seed database state or files
    /// before the PTY session starts.
    setup: Option<FeatureSetupHook>,
    /// Terminal column count used for the PTY proof run.
    terminal_cols: u16,
    /// Terminal row count used for the PTY proof run.
    terminal_rows: u16,
    /// Whether to initialize a git repository in the workdir.
    with_git: bool,
    /// Optional Zola page metadata for auto-generation.
    zola_page: Option<ZolaFeaturePage>,
}

/// Boxed setup hook used by [`FeatureTest`] before launching the PTY session.
type SetupFuture<'a> = Pin<Box<dyn Future<Output = Result<(), Box<dyn std::error::Error>>> + 'a>>;
type AssertFuture<'a> = Pin<Box<dyn Future<Output = ()> + 'a>>;
type FeatureSetupHook = Box<dyn for<'a> FnOnce(&'a BuilderEnv) -> SetupFuture<'a>>;

impl FeatureTest {
    /// Create a new feature test builder with the given name.
    ///
    /// The name is used as the GIF filename stem and Zola page filename.
    pub(crate) fn new(name: impl Into<String>) -> Self {
        Self {
            binary: None,
            child_args: Vec::new(),
            child_env: vec![
                (
                    PINNED_CLOCK_ENV_VAR.to_string(),
                    PINNED_CLOCK_UNIX_SECONDS.to_string(),
                ),
                (
                    PINNED_CLOCK_UTC_OFFSET_ENV_VAR.to_string(),
                    PINNED_CLOCK_UTC_OFFSET_SECONDS.to_string(),
                ),
                (PINNED_DISPLAY_VERSION_ENV_VAR.to_string(), "1".to_string()),
            ],
            inherit_system_path: true,
            name: name.into(),
            setup: None,
            terminal_cols: DEFAULT_TERMINAL_COLS,
            terminal_rows: DEFAULT_TERMINAL_ROWS,
            with_git: false,
            zola_page: None,
        }
    }

    /// Configure an environment setup hook that runs after optional git
    /// initialization and before the PTY session starts.
    pub(crate) fn setup(
        mut self,
        setup: impl for<'a> FnOnce(&'a BuilderEnv) -> SetupFuture<'a> + 'static,
    ) -> Self {
        self.setup = Some(Box::new(setup));

        self
    }

    /// Add an environment variable for the PTY session and VHS recording.
    pub(crate) fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.child_env.push((key.into(), value.into()));

        self
    }

    /// Launches the PTY proof from `binary`, such as a copy of `agentty` the
    /// scenario removes while it runs, instead of the built binary. VHS
    /// recordings still use the built binary.
    pub(crate) fn binary(mut self, binary: PathBuf) -> Self {
        self.binary = Some(binary);

        self
    }

    /// Adds launch arguments to a PTY-only scenario.
    pub(crate) fn args(mut self, args: impl IntoIterator<Item = String>) -> Self {
        self.child_args.extend(args);

        self
    }

    /// Enable git initialization in the test workdir.
    ///
    /// Required for tests that exercise worktree-dependent features like
    /// session creation.
    pub(crate) fn with_git(mut self) -> Self {
        self.with_git = true;

        self
    }

    /// Configure the PTY terminal dimensions used while running the feature
    /// proof.
    pub(crate) fn with_terminal_size(mut self, cols: u16, rows: u16) -> Self {
        self.terminal_cols = cols;
        self.terminal_rows = rows;

        self
    }

    /// Run the PTY proof and VHS tape with only deterministic stub
    /// executables on `PATH`.
    pub(crate) fn with_stub_only_path(mut self) -> Self {
        self.inherit_system_path = false;

        self
    }

    /// Configure Zola feature page auto-generation.
    ///
    /// When set, the test runner writes a minimal `.md` frontmatter page
    /// to `docs/site/content/features/{name}.md` if it does not already
    /// exist.
    pub(crate) fn zola(mut self, title: &str, description: &str, weight: u32) -> Self {
        self.zola_page = Some(ZolaFeaturePage {
            title: title.to_string(),
            description: description.to_string(),
            weight,
        });

        self
    }

    /// Run the feature test: build scenario, execute, assert, generate GIF.
    ///
    /// The `build_scenario` closure receives a fresh [`Scenario`] with the
    /// feature name and should return it after composing journeys and steps.
    /// The `assert` closure receives the final frame and proof report for
    /// semantic assertions.
    pub(crate) async fn run(
        mut self,
        build_scenario: impl FnOnce(Scenario) -> Scenario,
        assert: impl for<'a> FnOnce(&'a TerminalFrame, &'a ProofReport) -> AssertFuture<'a>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let _test_guard = acquire_e2e_test_lock().await;
        let temp = tempfile::TempDir::new()?;
        let env = BuilderEnv::new(temp.path())?;

        if self.with_git {
            env.init_git()?;
        }

        open_database(&env).await?;

        if let Some(setup) = self.setup.take() {
            setup(&env).await?;
        }

        env.snapshot_replay_database().await?;
        let scenario = build_scenario(Scenario::new(&self.name));
        let vhs_binary_path = env.create_vhs_launcher(&cargo_bin("agentty"))?;
        let binary = self.binary.clone().unwrap_or_else(|| cargo_bin("agentty"));
        let (path_env, mut owned_pairs) = if self.inherit_system_path {
            (env.path_with_stub_bin(), env.as_vhs_env_pairs())
        } else {
            let path_env = env.stub_only_path();

            (path_env.clone(), env.as_vhs_env_pairs_with_path(path_env))
        };
        let mut builder = env.builder_with_path_and_size(
            &binary,
            path_env,
            self.terminal_cols,
            self.terminal_rows,
        );
        for (key, value) in &self.child_env {
            builder = builder.env(key.clone(), value.clone());
            owned_pairs.push((key.clone(), value.clone()));
        }
        builder = builder.args(&self.child_args);

        // Without an output directory testty reports `NoOutputDir` and skips
        // VHS altogether, so an opt-out run costs nothing and cannot dirty
        // the docs tree.
        //
        // Any frame showing a live session carries that session's generated
        // worktree hash, which is fresh on every run. Redacting it keeps the
        // freshness hash tied to the UI instead of the UUID, so a committed GIF
        // stays valid until the UI itself moves.
        let mut demo = FeatureDemo::new(&self.name)
            .redact(session_worktree_redaction())
            .redact(agentty_version_redaction());
        if let Some(gif_mode) =
            feature_gif_mode_for_run(resolve_gif_mode(), &self.name, self.zola_page.is_some())
        {
            demo = demo.gif_output_dir(feature_output_dir()).gif_mode(gif_mode);
        }

        let result = tokio::task::spawn_blocking(move || {
            let env_pairs: Vec<(&str, &str)> = owned_pairs
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_str()))
                .collect();

            demo.run(&scenario, builder, &vhs_binary_path, &env_pairs)
                .map_err(|error| std::io::Error::other(format!("feature demo failed: {error}")))
        })
        .await??;

        self.validate_gif_status(&result.gif_status).map_err(
            |error| -> Box<dyn std::error::Error> {
                if result.gif_status.is_stale() {
                    format!("{error}\n{}", capture_frames_text(&result.report)).into()
                } else {
                    error
                }
            },
        )?;

        assert(&result.frame, &result.report).await;

        // A published feature page must always have its GIF committed
        // alongside it, so the page is only written once a GIF exists on
        // disk. Runs without VHS installed skip GIF work entirely and must
        // not leave a page pointing at a missing asset.
        if gif_exists_on_disk(&result.gif_status)
            && let Some(zola_page) = self.zola_page
        {
            zola_page.ensure(&self.name);
        }

        Ok(())
    }

    /// Validates the GIF generation result for this feature.
    ///
    /// A stale GIF is an error in check mode when a committed sidecar drifted
    /// or the GIF itself is missing. Existing GIFs without sidecars are
    /// tolerated so the check gate can be enabled before every historical GIF
    /// has been re-recorded with a hash baseline.
    fn validate_gif_status(
        &self,
        gif_status: &GifStatus,
    ) -> Result<(), Box<dyn std::error::Error>> {
        // Explicitly whitelist benign variants and fail on every error-like
        // variant. The wildcard is intentionally an error so a new variant
        // behind `#[non_exhaustive]` cannot be silently ignored.
        match gif_status {
            GifStatus::Generated(_)
            | GifStatus::CacheHit(_)
            | GifStatus::Fresh { .. }
            | GifStatus::VhsNotInstalled
            | GifStatus::NoOutputDir => Ok(()),
            GifStatus::Stale {
                gif_path,
                committed: None,
                committed_error: None,
                ..
            } if gif_path.is_file() => Ok(()),
            GifStatus::Stale {
                gif_path,
                current,
                committed,
                committed_error,
            } => {
                let committed_error_detail = committed_error
                    .as_ref()
                    .map_or_default(|err| format!(", committed sidecar error: {err}"));

                Err(std::io::Error::other(format!(
                    "Feature GIF is stale for {}: {} has current hash {current}, committed hash \
                     {committed:?}{committed_error_detail}",
                    self.name,
                    gif_path.display(),
                ))
                .into())
            }
            GifStatus::DirCreateFailed(err) => Err(std::io::Error::other(format!(
                "Feature GIF dir creation failed for {}: {err}",
                self.name
            ))
            .into()),
            GifStatus::TapeExecutionFailed(err) => Err(std::io::Error::other(format!(
                "VHS tape execution failed for {}: {err}",
                self.name
            ))
            .into()),
            other => Err(std::io::Error::other(format!(
                "Feature GIF generation returned an unrecognized status for {}: {other:?}. Update \
                 the FeatureTest harness to handle the new GifStatus variant.",
                self.name,
            ))
            .into()),
        }
    }
}

impl BuilderEnv {
    /// Initialize a git repository in the workdir so sessions can create
    /// worktrees.
    ///
    /// Sets up a `main` branch with an empty initial commit and minimal git
    /// config for the test environment.
    ///
    /// # Errors
    ///
    /// Returns an error if any git command fails.
    pub(crate) fn init_git(&self) -> std::io::Result<()> {
        let run = |args: &[&str]| -> std::io::Result<()> {
            let output = std::process::Command::new("git")
                .args(args)
                .current_dir(&self.workdir)
                .output()?;
            if !output.status.success() {
                return Err(std::io::Error::other(format!(
                    "git {} failed: {}",
                    args.join(" "),
                    String::from_utf8_lossy(&output.stderr)
                )));
            }

            Ok(())
        };
        run(&["init", "-b", "main"])?;
        run(&["config", "user.email", "test@test.com"])?;
        run(&["config", "user.name", "Test"])?;
        run(&["commit", "--allow-empty", "-m", "init"])
    }
}

/// File-backed gate that holds a stub command until the scenario releases it.
///
/// Stub scripts block on [`ReleaseGate::shell_wait`] instead of a fixed
/// `sleep`, so a turn stays active exactly until the scenario has asserted
/// what it needs, however loaded the host is. VHS replaces
/// [`Step::Eventually`] callbacks with sleeps, so published fixtures use
/// [`VHS_REPLAY_ENV_VAR`] to select recording delays during replay.
#[derive(Clone)]
pub(crate) struct ReleaseGate {
    directory: std::sync::Arc<tempfile::TempDir>,
}

impl ReleaseGate {
    /// Create an unreleased gate in a fresh temporary directory.
    ///
    /// # Errors
    ///
    /// Returns an error if the temporary directory cannot be created.
    pub(crate) fn new() -> std::io::Result<Self> {
        Ok(Self {
            directory: std::sync::Arc::new(tempfile::tempdir()?),
        })
    }

    /// Shell statement that waits until the gate is released.
    ///
    /// The wait also ends when the gate directory is removed, so a stub left
    /// running by a cancelled or failed scenario cannot poll forever.
    pub(crate) fn shell_wait(&self) -> String {
        let quote = |path: &Path| path.to_string_lossy().replace('\'', "'\"'\"'");
        let (directory, path) = (quote(self.directory.path()), quote(&self.path()));

        format!("until [ -f '{path}' ] || [ ! -d '{directory}' ]; do sleep 0.05; done")
    }

    /// Journey step that releases the gate once, immediately.
    ///
    /// The step owns a clone of the gate so its directory outlives the
    /// scenario builder that created the step.
    pub(crate) fn release(&self) -> Journey {
        let gate = self.clone();

        Journey::new("release_gate")
            .with_description("Release the stub command held by the gate")
            .step(Step::eventually(
                Duration::from_secs(1),
                Duration::from_millis(10),
                move |frame| match std::fs::write(gate.path(), "released") {
                    Ok(()) => Ok(()),
                    // Retries the write on the next poll; on timeout the
                    // failure names the I/O error.
                    Err(error) => assertion::match_text_in_region(
                        frame,
                        &format!("E2E gate released ({error})"),
                        &Region::full(frame.cols(), frame.rows()),
                    ),
                },
            ))
    }

    /// Blocks the calling thread until the gate is released, returning
    /// `false` when `timeout` elapses first. In-process fixtures, such as a
    /// scripted provider, wait on it from their own threads.
    pub(crate) fn wait_blocking(&self, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while !self.path().is_file() {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }

        true
    }

    fn path(&self) -> PathBuf {
        self.directory.path().join("released")
    }
}

// ---------------------------------------------------------------------------
// Agentty-specific Journey builders
// ---------------------------------------------------------------------------

/// Wait for agentty to start up and render its initial frame.
///
/// Returns once the header is visible and background agent CLI version
/// checks have finished, so the scenario can start interacting with the app.
/// Later steps wait for the content they depend on; use
/// [`wait_for_settled_agentty_startup`] when the next step captures the
/// startup frame itself.
pub(crate) fn wait_for_agentty_startup() -> Journey {
    Journey::new("agentty_startup")
        .with_description("Wait for agentty startup and initial render")
        .step(Step::wait_for_text("Agentty", 30000))
        .step(wait_for_agent_cli_versions())
}

/// Wait for agentty to start up and render a stable initial frame.
///
/// Extends [`wait_for_agentty_startup`] with a stable-frame wait for
/// scenarios that capture the startup frame before any other wait.
pub(crate) fn wait_for_settled_agentty_startup() -> Journey {
    wait_for_agentty_startup().step(Step::wait_for_stable_frame(300, 5000))
}

/// Wait until background agent CLI version checks stop showing their
/// loading label, so startup captures never depend on how quickly those
/// checks finish. Pages without the version panel pass immediately.
fn wait_for_agent_cli_versions() -> Step {
    Step::eventually(
        SESSION_TRANSITION_TIMEOUT,
        SESSION_TRANSITION_POLL,
        |frame| assertion::match_not_visible(frame, AGENT_CLI_VERSION_LOADING_LABEL),
    )
}

/// Label the project page shows while an agent CLI version check runs.
const AGENT_CLI_VERSION_LOADING_LABEL: &str = "updating...";

/// Wait until every `visible` needle renders and no `hidden` needle does.
///
/// Replaces a stable-frame wait in regression-only scenarios whose next
/// capture or assertion depends on exactly this content. Pair `hidden`
/// needles with at least one `visible` needle: a hidden-only check returns on
/// the first frame without the text, so checks that text stays absent keep a
/// stable-frame wait instead. VHS replays
/// `Step::eventually` as a sleep for its full timeout, so published
/// scenarios wait for text or a stable frame instead.
pub(crate) fn wait_for_frame_text(
    visible: &'static [&'static str],
    hidden: &'static [&'static str],
) -> Step {
    Step::eventually(
        SESSION_TRANSITION_TIMEOUT,
        SESSION_TRANSITION_POLL,
        move |frame| {
            let full = Region::full(frame.cols(), frame.rows());
            for needle in visible {
                assertion::match_text_in_region(frame, needle, &full)?;
            }
            for needle in hidden {
                assertion::match_not_visible(frame, needle)?;
            }

            Ok(())
        },
    )
}

/// Wait until the top status bar shows `project_name` as the active project.
///
/// Only the top row is matched because the project switcher popup and the
/// project list also render bare project names. Published scenarios wait for
/// the footer project path instead, because VHS replays `Step::eventually` as
/// a sleep for its full timeout.
pub(crate) fn wait_for_active_project(project_name: &'static str) -> Step {
    Step::eventually(
        SESSION_TRANSITION_TIMEOUT,
        SESSION_TRANSITION_POLL,
        move |frame| match_active_project(frame, project_name),
    )
}

/// Match that the top status bar shows `project_name` as the active project.
///
/// # Errors
///
/// Returns the assertion failure when the top row lacks `project_name`.
pub(crate) fn match_active_project(
    frame: &TerminalFrame,
    project_name: &str,
) -> assertion::MatchResult {
    assertion::match_text_in_region(frame, project_name, &Region::top_row(frame.cols()))
}

/// Switch to a tab by pressing `Tab` and waiting for page-specific content.
///
/// Waiting for content unique to the destination avoids accepting an
/// unchanged but stable frame before a slower application processes the key.
pub(crate) fn switch_to_tab(tab_name: &str) -> Journey {
    Journey::new(format!("switch_to_{tab_name}"))
        .with_description(format!("Press Tab and wait for the '{tab_name}' page"))
        .step(Step::press_key("Tab"))
        .step(Step::wait_for_text(tab_page_marker(tab_name), 5000))
}

/// Switch to a tab by pressing `BackTab` and waiting for page-specific content.
///
/// Waiting for content unique to the destination avoids accepting an
/// unchanged but stable frame before a slower application processes the key.
pub(crate) fn switch_to_tab_reverse(tab_name: &str) -> Journey {
    Journey::new(format!("switch_back_to_{tab_name}"))
        .with_description(format!("Press BackTab and wait for the '{tab_name}' page"))
        .step(Step::press_key("BackTab"))
        .step(Step::wait_for_text(tab_page_marker(tab_name), 5000))
}

/// Sessions table column header absent from the Projects and Settings pages.
const SESSIONS_TABLE_HEADER_MARKER: &str = "Timer";

/// Return content rendered only on the requested primary tab page.
fn tab_page_marker(tab_name: &str) -> &'static str {
    match tab_name {
        "Projects" => "Activity",
        "Sessions" => SESSIONS_TABLE_HEADER_MARKER,
        "Settings" => "Default Smart Model",
        "Platform" => "Address ",
        _ => "<unsupported E2E tab>",
    }
}

/// One Settings tab row, so scenarios select rows by name instead of `j`
/// counts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum SettingsRow {
    Theme,
    MaxSubagents,
    GraphWriters,
    FreeDiskFloor,
    DefaultSmartModel,
    DefaultFastModel,
    DefaultReviewModel,
    CoauthoredByAgentty,
    LaunchConfigurations,
    DefaultResponseStyle,
    AutoAddressComments,
    ShareHostCaches,
}

impl SettingsRow {
    /// Rows in on-screen order, global rows first. Keep aligned with the
    /// Settings tab.
    const ORDER: [Self; 12] = [
        Self::Theme,
        Self::MaxSubagents,
        Self::GraphWriters,
        Self::FreeDiskFloor,
        Self::DefaultSmartModel,
        Self::DefaultFastModel,
        Self::DefaultReviewModel,
        Self::CoauthoredByAgentty,
        Self::LaunchConfigurations,
        Self::DefaultResponseStyle,
        Self::AutoAddressComments,
        Self::ShareHostCaches,
    ];

    /// Returns the `snake_case` name used for this row's journey.
    fn journey_name(self) -> &'static str {
        match self {
            Self::Theme => "theme",
            Self::MaxSubagents => "max_subagents",
            Self::GraphWriters => "graph_writers",
            Self::FreeDiskFloor => "free_disk_floor",
            Self::DefaultSmartModel => "default_smart_model",
            Self::DefaultFastModel => "default_fast_model",
            Self::DefaultReviewModel => "default_review_model",
            Self::CoauthoredByAgentty => "coauthored_by_agentty",
            Self::LaunchConfigurations => "launch_configurations",
            Self::DefaultResponseStyle => "default_response_style",
            Self::AutoAddressComments => "auto_address_comments",
            Self::ShareHostCaches => "share_host_caches",
        }
    }
}

/// Moves the Settings selection from the initial `Theme` row to `row` by
/// pressing `j`.
pub(crate) fn move_to_settings_row(row: SettingsRow) -> Journey {
    let row_offset = SettingsRow::ORDER
        .iter()
        .position(|candidate| *candidate == row)
        .unwrap_or_default();
    let mut journey = Journey::new(format!("move_to_{}", row.journey_name()));
    for _ in 0..row_offset {
        journey = journey.step(Step::press_key("j"));
    }

    journey
}

/// Open the quit confirmation dialog by pressing `q`.
///
/// Waits for the dialog to render with a stable frame.
pub(crate) fn open_quit_dialog() -> Journey {
    Journey::new("open_quit_dialog")
        .with_description("Press q and wait for quit confirmation dialog")
        .step(Step::press_key("q"))
        .step(Step::wait_for_stable_frame(300, 3000))
}

/// Open the help overlay by pressing `?`.
///
/// Waits for the overlay to render with a stable frame.
pub(crate) fn open_help_overlay() -> Journey {
    Journey::new("open_help_overlay")
        .with_description("Press ? and wait for help overlay")
        .step(Step::press_key("?"))
        .step(Step::wait_for_stable_frame(300, 3000))
}

/// Tab-bar label that only renders while a list tab is visible.
///
/// The session chat view replaces the tab bar with the session header, so the
/// padded `Sessions` tab label is a reliable predicate target for the
/// eventually waiter that detects when the back-to-list transition has
/// completed.
const SESSION_LIST_TAB_MARKER: &str = " Sessions ";

/// Number of top rows scanned for the list tab bar: the status bar plus the
/// blank spacer row, tab row, and bottom rule below it.
const SESSION_LIST_TAB_ROWS: u16 = 4;

/// Wait budget for predicate-driven session-view transitions.
///
/// Five seconds covers slow CI workers without masking real regressions: a
/// faster settle short-circuits the waiter on the first matching poll, and
/// a true regression still surfaces a structured `AssertionFailure` instead
/// of an opaque over-sleep.
const SESSION_TRANSITION_TIMEOUT: Duration = Duration::from_secs(5);

/// Polling cadence for the predicate-driven waiters above.
///
/// Fifty milliseconds keeps idle-CPU cost low while still finishing within
/// a single render frame on healthy hosts.
const SESSION_TRANSITION_POLL: Duration = Duration::from_millis(50);

/// Wait until the currently selected session has opened into chat view.
///
/// Session-scoped frames show the session worktree branch in the bottom
/// footer bar, while the list keeps project context there. The prompt
/// composer also shows the session branch, so the waiter additionally requires
/// its footer to be gone; a timeout surfaces a structured `AssertionFailure`.
pub(crate) fn wait_for_session_view() -> Step {
    Step::eventually(
        SESSION_TRANSITION_TIMEOUT,
        SESSION_TRANSITION_POLL,
        |frame| {
            let rows = frame.rows();
            let footer_bar = Region::new(0, rows.saturating_sub(1), frame.cols(), 1.min(rows));

            assertion::match_text_in_region(frame, SESSION_WORKTREE_PREFIX, &footer_bar)?;
            assertion::match_not_visible(frame, PROMPT_COMPOSER_FOOTER_MARKER)
        },
    )
}

/// Wait until the app has returned to the Sessions list view.
pub(crate) fn wait_for_session_list() -> Step {
    Step::eventually(
        SESSION_TRANSITION_TIMEOUT,
        SESSION_TRANSITION_POLL,
        |frame| {
            let tab_bar = Region::new(0, 0, frame.cols(), SESSION_LIST_TAB_ROWS.min(frame.rows()));

            assertion::match_text_in_region(frame, SESSION_LIST_TAB_MARKER, &tab_bar)
        },
    )
}

/// Press `Enter` and wait for the selected session view to render.
pub(crate) fn open_selected_session_view() -> Journey {
    Journey::new("open_selected_session_view")
        .with_description("Press Enter and wait for the session view")
        .step(Step::press_key("Enter"))
        .step(wait_for_session_view())
}

/// Decline the watch question asked after confirming the review-request branch
/// name, which publishes the review request without watching it.
pub(crate) fn decline_review_watch_before_publish() -> Journey {
    Journey::new("decline_review_watch_before_publish")
        .with_description("Decline watching the review request before it is published")
        .step(Step::wait_for_text("Auto-resolve checks", 5000))
        .step(Step::press_key("n"))
}

/// Confirm the remote the first publish of a project asks about, using the
/// addresses the session recorded.
pub(crate) fn confirm_remote_before_publish() -> Journey {
    Journey::new("confirm_remote_before_publish")
        .with_description("Confirm the remote the session publishes to")
        .step(Step::wait_for_text(
            "Confirm where this project publishes",
            5000,
        ))
        .step(Step::press_key("y"))
}

/// Press `q` and wait for the Sessions list to render.
pub(crate) fn return_to_session_list() -> Journey {
    Journey::new("return_to_session_list")
        .with_description("Press q and wait for the session list")
        .step(Step::press_key("q"))
        .step(wait_for_session_list())
}

/// Footer help prefix rendered while a prompt composer is focused and
/// accepting input.
const PROMPT_COMPOSER_FOOTER_MARKER: &str = "Tab: focus | Enter: send";

/// Press `a`, accept the regular-session default, and wait for the prompt
/// composer.
///
/// Requires the Sessions tab to be active.
pub(crate) fn open_new_session_prompt() -> Journey {
    Journey::new("open_new_session_prompt")
        .with_description("Press a, accept the regular session, and wait for the composer")
        .step(Step::press_key("a"))
        .step(Step::press_key("Enter"))
        .step(wait_for_prompt_composer())
}

/// Wait until a prompt composer is focused and accepts input.
pub(crate) fn wait_for_prompt_composer() -> Step {
    Step::wait_for_text(PROMPT_COMPOSER_FOOTER_MARKER, 5000)
}

/// Create a session with a prompt, submit it, and return to the Sessions
/// list.
///
/// Presses `a` to open the creation selector, accepts the regular-session
/// default with `Enter`, types `"test"`, submits with `Enter` (which starts
/// the agent asynchronously while the session persists), and presses `q` from
/// the session view to return to the list.
///
/// Uses predicate-driven `eventually` waits keyed off view and list markers
/// because the agent may produce continuous output after submit, so a
/// stable-frame wait can never settle.
///
/// Requires the Sessions tab to be active and a git-initialized workdir.
pub(crate) fn create_session_and_return_to_list() -> Journey {
    create_session_with_prompt_and_return_to_list("test")
}

/// Create a session with a caller-provided prompt, submit it, and return to
/// the Sessions list.
///
/// Uses predicate-driven `eventually` waits keyed off view and list markers
/// because the agent may produce continuous output after submit, so a
/// stable-frame wait can never settle.
///
/// Requires the Sessions tab to be active and a git-initialized workdir.
pub(crate) fn create_session_with_prompt_and_return_to_list(prompt: &str) -> Journey {
    Journey::new("create_session")
        .with_description(format!(
            "Create regular session via a, type {prompt}, submit, return to list"
        ))
        .step(Step::press_key("a"))
        .step(Step::press_key("Enter"))
        .step(wait_for_prompt_composer())
        .step(Step::write_text(prompt))
        .step(Step::wait_for_text(prompt, 3000))
        .step(Step::press_key("Enter"))
        .step(wait_for_session_view())
        .step(Step::press_key("q"))
        .step(wait_for_session_list())
}

#[cfg(test)]
#[path = "common_test.rs"]
mod tests;
