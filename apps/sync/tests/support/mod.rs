//! What the process tests share: the built binary as a child process whose
//! structured logs are read line by line, plain HTTP and MCP calls to it, a
//! database of its own on the test Postgres, and a project with a token in a
//! store that the binary is then started on.

use std::error::Error;
use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ag_sync::body::{CreateProject, CreateToken};
use ag_sync::clock::{Clock, SystemClock};
use ag_sync::domain::account::Account;
use ag_sync::domain::idea::IdeaId;
use ag_sync::domain::project::{ProjectAccess, ProjectId, ProjectKey};
use ag_sync::entropy::OsEntropy;
use ag_sync::service::SyncService;
use ag_sync::store::Store;
use ag_sync::store::sqlite::SqliteStore;
use ag_sync_types::model::Actor;
use ag_sync_types::proposal::Proposal;
use serde_json::{Value, json};
use sqlx::postgres::PgConnectOptions;
use sqlx::{AssertSqlSafe, Connection, PgConnection};
use tokio::sync::Notify;

/// Result type for tests and the helpers they share.
pub(crate) type TestResult<Value = ()> = Result<Value, Box<dyn Error + Send + Sync>>;

/// Longest wait for a log line, an answer, or the process to exit.
pub(crate) const PROCESS_TIMEOUT: Duration = Duration::from_secs(20);

/// The project the tests work in.
pub(crate) const PROJECT: &str = "acme";

/// The address `container/test-db.sh` publishes.
const DEFAULT_DATABASE_URL: &str = "postgres://postgres:postgres@127.0.0.1:54330/postgres";

/// How many databases this process created, which keeps their names apart.
static CREATED: AtomicU32 = AtomicU32::new(0);

/// Returns the command that runs `sync-server` with `arguments` and
/// `environment` on top of an environment without any `SYNC_` variable of the
/// machine running the tests. The rest stays, so a coverage run still records
/// the binary.
pub(crate) fn command(arguments: &[&str], environment: &[(&str, &str)]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sync-server"));
    for (name, _) in std::env::vars().filter(|(name, _)| name.starts_with("SYNC_")) {
        command.env_remove(name);
    }
    command
        .args(arguments)
        .envs(environment.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    command
}

/// Runs `command` to its end and returns its output.
pub(crate) fn run_to_completion(mut command: Command) -> TestResult<Output> {
    let child = command.spawn()?;
    let pid = child.id();
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    let (sender, receiver) = channel();
    std::thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    loop {
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(output) => return Ok(output?),
            Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
            Err(_) => {
                Command::new("kill")
                    .args(["-KILL".to_owned(), pid.to_string()])
                    .status()?;
                let _ = receiver.recv_timeout(PROCESS_TIMEOUT);

                return Err("the process did not end in time".into());
            }
        }
    }
}

/// Returns the standard output and error of `output` as one text.
pub(crate) fn all_text(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Returns the JSON log lines of `stdout`.
pub(crate) fn log_lines(stdout: &str) -> TestResult<Vec<Value>> {
    stdout
        .lines()
        .map(|line| Ok(serde_json::from_str(line)?))
        .collect()
}

/// A running `sync-server serve` and what it logged so far.
pub(crate) struct Server {
    pub(crate) logs: Vec<String>,
    child: Child,
    lines: Receiver<String>,
}

impl Server {
    /// Starts `sync-server serve` with `arguments` and `environment`, listening
    /// on a free port unless they name one.
    pub(crate) fn start(arguments: &[&str], environment: &[(&str, &str)]) -> TestResult<Self> {
        let mut line = vec!["serve", "--listen", "127.0.0.1:0"];
        line.extend_from_slice(arguments);
        let mut child = command(&line, environment).spawn()?;
        let stdout = child.stdout.take().ok_or("the child has no stdout")?;
        let (sender, lines) = channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    break;
                }
            }
        });

        Ok(Self {
            child,
            lines,
            logs: Vec::new(),
        })
    }

    /// Waits for the log line whose message is `message`, and returns it.
    pub(crate) fn log_line(&mut self, message: &str) -> TestResult<Value> {
        let deadline = Instant::now() + PROCESS_TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let line = self
                .lines
                .recv_timeout(left)
                .map_err(|_| format!("no log line `{message}` in time: {:?}", self.logs))?;
            self.logs.push(line.clone());
            let parsed: Value = serde_json::from_str(&line)?;
            if parsed["fields"]["message"] == message {
                return Ok(parsed);
            }
        }
    }

    /// Waits until the service listens, and returns its address.
    pub(crate) fn listening_address(&mut self) -> TestResult<SocketAddr> {
        let line = self.log_line("sync-server listening")?;

        Ok(SocketAddr::from_str(
            line["fields"]["address"].as_str().unwrap_or_default(),
        )?)
    }

    /// Sends the signal `name`, such as `TERM`, to the process.
    pub(crate) fn signal(&self, name: &str) -> TestResult {
        let status = Command::new("kill")
            .args([format!("-{name}"), self.child.id().to_string()])
            .status()?;
        status.success().then_some(()).ok_or("kill failed".into())
    }

    /// Stops the process with `SIGTERM` and waits for it to end cleanly.
    pub(crate) fn stop(&mut self) -> TestResult<ExitStatus> {
        self.signal("TERM")?;
        self.log_line("stop signal received")?;
        self.log_line("sync-server stopped")?;

        self.exit_status()
    }

    /// Waits for the process to exit, and returns how.
    pub(crate) fn exit_status(&mut self) -> TestResult<ExitStatus> {
        let deadline = Instant::now() + PROCESS_TIMEOUT;
        loop {
            if let Some(status) = self.child.try_wait()? {
                return Ok(status);
            }
            if Instant::now() >= deadline {
                return Err("the process did not exit in time".into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Returns everything logged so far, after waiting for the process to end
    /// and for its output to be read.
    pub(crate) fn all_logs(&mut self) -> String {
        while let Ok(line) = self.lines.recv_timeout(Duration::from_millis(500)) {
            self.logs.push(line);
        }

        self.logs.join("\n")
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An answer to a plain HTTP request: the status and the body.
pub(crate) struct Answer {
    pub(crate) body: String,
    pub(crate) status: u16,
}

impl Answer {
    /// Returns the body as JSON.
    pub(crate) fn json(&self) -> TestResult<Value> {
        Ok(serde_json::from_str(&self.body)?)
    }
}

/// Sends `GET path` to `address`.
pub(crate) async fn get(address: SocketAddr, path: &str) -> TestResult<Answer> {
    let response = reqwest::get(format!("http://{address}{path}")).await?;

    Ok(Answer {
        status: response.status().as_u16(),
        body: response.text().await?,
    })
}

/// Calls the MCP tool `tool` of `project` with `arguments`, as the holder of
/// `token` (none sends no credential).
pub(crate) async fn mcp(
    address: SocketAddr,
    project: &str,
    token: Option<&str>,
    tool: &str,
    arguments: &Value,
) -> TestResult<Answer> {
    let params = json!({ "name": tool, "arguments": arguments });

    rpc(address, project, token, "tools/call", &params).await
}

/// Returns the names of the tools the server lists to the holder of `token`.
pub(crate) async fn tool_names(address: SocketAddr, token: &str) -> TestResult<Vec<String>> {
    let answer = rpc(address, PROJECT, Some(token), "tools/list", &json!({})).await?;

    Ok(answer.json()?["result"]["tools"]
        .as_array()
        .ok_or("the answer lists no tools")?
        .iter()
        .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
        .collect())
}

/// Sends the MCP request `method` with `params` to the address of `project`,
/// as the holder of `token` (none sends no credential).
async fn rpc(
    address: SocketAddr,
    project: &str,
    token: Option<&str>,
    method: &str,
    params: &Value,
) -> TestResult<Answer> {
    let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
    let mut request = reqwest::Client::new()
        .post(format!("http://{address}/mcp/{project}"))
        .header("accept", "application/json, text/event-stream")
        .json(&body);
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await?;

    Ok(Answer {
        status: response.status().as_u16(),
        body: response.text().await?,
    })
}

/// Returns the text a tool answered.
pub(crate) fn tool_text(answer: &Answer) -> TestResult<String> {
    Ok(answer.json()?["result"]["content"][0]["text"]
        .as_str()
        .ok_or("the answer has no text")?
        .to_owned())
}

/// Files the task `title` under the project's first milestone as `token`, and
/// returns its number.
pub(crate) async fn create_task(address: SocketAddr, token: &str, title: &str) -> TestResult<u64> {
    let answer = mcp(
        address,
        PROJECT,
        Some(token),
        "create_task",
        &json!({
            "acceptance_criteria": ["It works"],
            "human_input": { "level": "none" },
            "title": title,
            "brief": "Brief of the task",
            "claim": false,
            "milestone": 1,
            "repository": "acme/app"
        }),
    )
    .await?;
    let text = tool_text(&answer)?;
    let number = text
        .split(|character: char| !character.is_ascii_digit())
        .find_map(|digits| digits.parse().ok())
        .ok_or_else(|| format!("no task number in {text}"))?;

    Ok(number)
}

/// Creates the project in `store`, owned by the account `account` whose
/// login is `login`.
pub(crate) async fn own_project(
    store: Arc<dyn Store>,
    account: u64,
    login: &str,
) -> TestResult<SyncService> {
    let service = SyncService::new(
        store,
        Arc::new(SystemClock),
        Arc::new(OsEntropy),
        1_000,
        Arc::new(Notify::new()),
    );
    service
        .create_project(
            account,
            &CreateProject {
                actor: Actor {
                    github_id: account,
                    github_login: login.to_owned(),
                },
                key: PROJECT.to_owned(),
                name: "Acme".to_owned(),
                repositories: vec!["acme/app".to_owned()],
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;

    Ok(service)
}

/// Creates the project and a token in `store`, as the account that owns it,
/// and returns the token.
pub(crate) async fn seed(store: Arc<dyn Store>) -> TestResult<String> {
    let account = 583_231;
    let service = own_project(store, account, "octocat").await?;
    let created = service
        .create_token(
            account,
            &CreateToken {
                github_login: "octocat".to_owned(),
                name: "laptop".to_owned(),
            },
        )
        .await
        .map_err(|error| format!("{error:?}"))?;

    Ok(created.token)
}

/// Takes an idea for the project `key` of the member `owner` in the `SQLite`
/// file, lets a planner propose one task titled `title` under a new
/// milestone, and returns the idea's identifier.
pub(crate) async fn propose_idea(
    file: &std::path::Path,
    owner: (u64, &str),
    key: &str,
    title: &str,
) -> TestResult<String> {
    let store = SqliteStore::open(file).await?;
    let access = ProjectAccess {
        member: owner.0,
        project: ProjectId {
            key: ProjectKey::parse(key).map_err(|error| format!("{error:?}"))?,
            owner: owner.0,
        },
    };
    let id = IdeaId::issue(&OsEntropy)?;
    let account = Account {
        github_id: owner.0,
        github_login: owner.1.to_owned(),
    };
    let now = SystemClock.now_ms();
    store
        .submit_idea(&access, &id, "Add a search to the tool", &account, now)
        .await
        .map_err(|error| format!("{error:?}"))?;
    store
        .take_idea(now + 1)
        .await
        .map_err(|error| format!("{error:?}"))?;
    let proposal: Proposal = serde_json::from_value(json!({
        "milestone": { "new": { "title": "Search", "goal": "Find work" } },
        "questions": ["Which index?"],
        "tasks": [{
            "acceptance_criteria": ["Search works"],
            "brief": "Add a search",
            "human_input": { "level": "none" },
            "repository": "acme/app",
            "title": title
        }]
    }))?;
    let proposed = store
        .propose_idea(&access, &id, now + 1, &proposal, now + 2)
        .await
        .map_err(|error| format!("{error:?}"))?;
    assert!(proposed);

    Ok(id.as_str().to_owned())
}

/// A new, empty database that the test owns until it calls
/// [`TestDatabase::remove`], on the throwaway Postgres that
/// `container/test-db.sh start` runs. `AGENTTY_TEST_DATABASE_URL` names
/// another server. A test never skips: without a server it fails.
pub(crate) struct TestDatabase {
    name: String,
    server: String,
}

impl TestDatabase {
    /// Creates the database.
    pub(crate) async fn create() -> TestResult<Self> {
        let server = std::env::var("AGENTTY_TEST_DATABASE_URL")
            .unwrap_or_else(|_| DEFAULT_DATABASE_URL.to_owned());
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let name = format!(
            "sync_server_test_{}_{}_{nanos}",
            std::process::id(),
            CREATED.fetch_add(1, Ordering::Relaxed),
        );
        let mut administrator = PgConnection::connect(&server).await.map_err(|error| {
            format!(
                "the test Postgres is not running; start it with container/test-db.sh start: \
                 {error}"
            )
        })?;
        sqlx::query(AssertSqlSafe(format!("CREATE DATABASE {name}")))
            .execute(&mut administrator)
            .await?;

        Ok(Self { name, server })
    }

    /// Returns the URL of the database.
    pub(crate) fn url(&self) -> String {
        let server = self
            .server
            .rsplit_once('/')
            .map_or(self.server.as_str(), |(server, _)| server);

        format!("{server}/{}", self.name)
    }

    /// Returns the options that connect to the database.
    pub(crate) fn options(&self) -> TestResult<PgConnectOptions> {
        Ok(PgConnectOptions::from_str(&self.server)?.database(&self.name))
    }

    /// Drops the database.
    pub(crate) async fn remove(self) -> TestResult {
        let mut administrator = PgConnection::connect(&self.server).await?;
        sqlx::query(AssertSqlSafe(format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        )))
        .execute(&mut administrator)
        .await?;

        Ok(())
    }
}
