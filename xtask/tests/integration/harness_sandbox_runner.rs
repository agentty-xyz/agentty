//! The Native Harness Sandbox workflows must ask for a macOS runner only when
//! the sandbox's inputs changed, and start a job again only when it never got
//! one.

#![cfg(unix)]

use std::error::Error;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::{fs, io};

use serde_json::{Value as Json, json};
use serde_yaml_ng::Value as Yaml;
use tempfile::TempDir;

const SANDBOX_WORKFLOW: &str = include_str!("../../../.github/workflows/harness-sandbox.yml");
const RETRY_WORKFLOW: &str = include_str!("../../../.github/workflows/harness-sandbox-retry.yml");

/// Answers each endpoint with its saved response and records every rerun. A
/// rerun without a saved response fails like `gh` does on an HTTP error.
const GH_STUB: &str = r#"#!/bin/sh
for argument; do
  case "$argument" in
  repos/*) endpoint=$argument;;
  created=*) printf '%s\n' "$argument" > created;;
  esac
done
case "$endpoint" in
*/pulls) cat pulls.json;;
*/harness-sandbox.yml/runs) cat runs.json;;
*/rerun)
  printf '%s\n' "$*" >> reruns
  [ ! -e refuse-reruns ];;
*/jobs)
  run=${endpoint%/jobs}
  cat "jobs-${run##*/}.json";;
*) exit 99;;
esac
"#;

/// Returns the step `id` of `job` in `workflow`.
fn workflow_step(workflow: &str, job: &str, id: &str) -> Result<Yaml, Box<dyn Error>> {
    let workflow: Yaml = serde_yaml_ng::from_str(workflow)?;

    Ok(workflow["jobs"][job]["steps"]
        .as_sequence()
        .ok_or("steps")?
        .iter()
        .find(|step| step["id"].as_str() == Some(id))
        .ok_or("step")?
        .clone())
}

/// Runs `step`'s script the way GitHub Actions runs a `shell: bash` step.
fn step_command(step: &Yaml, directory: &Path) -> Result<Command, Box<dyn Error>> {
    let mut command = Command::new("bash");
    command
        .args(["--noprofile", "--norc", "-e", "-o", "pipefail", "-c"])
        .arg(step["run"].as_str().ok_or("run command")?)
        .current_dir(directory);

    Ok(command)
}

/// A checkout whose `origin` holds one base commit.
struct Checkout {
    base: String,
    directory: TempDir,
}

impl Checkout {
    fn new() -> Result<Self, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let mut checkout = Self {
            base: String::new(),
            directory,
        };
        checkout.git(&["init", "--quiet"])?;
        checkout.git(&["remote", "add", "origin", "."])?;
        checkout.commit("README.md")?;
        checkout.base = checkout.git(&["rev-parse", "HEAD"])?;

        Ok(checkout)
    }

    /// Merges a branch that adds a file at `path` into a base branch that moved
    /// on by a sandbox input, as GitHub does for a pull request.
    fn merge(&self, path: &str) -> Result<(), Box<dyn Error>> {
        self.git(&["checkout", "--quiet", "-b", "change"])?;
        self.commit(path)?;
        self.git(&["checkout", "--quiet", "-b", "target", &self.base])?;
        self.commit("mise.lock")?;
        self.git(&["merge", "--quiet", "--no-ff", "--no-edit", "change"])?;

        Ok(())
    }

    /// Commits a new file at `path`.
    fn commit(&self, path: &str) -> Result<(), Box<dyn Error>> {
        let file = self.directory.path().join(path);
        fs::create_dir_all(file.parent().ok_or("parent directory")?)?;
        fs::write(file, path)?;
        self.git(&["add", "--all"])?;
        self.git(&["commit", "--quiet", "--message", path])?;

        Ok(())
    }

    fn git(&self, arguments: &[&str]) -> Result<String, Box<dyn Error>> {
        let output = Command::new("git")
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(arguments)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .current_dir(self.directory.path())
            .output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }

        Ok(String::from_utf8(output.stdout)?.trim().to_string())
    }

    /// Returns the `native` output that the decision step writes.
    fn decide(&self, event: &str, base: &str) -> Result<String, Box<dyn Error>> {
        let step = workflow_step(SANDBOX_WORKFLOW, "changes", "inputs")?;
        let output_file = self.directory.path().join(".git/github-output");
        let _ = fs::remove_file(&output_file);
        let output = step_command(&step, self.directory.path())?
            .env("BASE", base)
            .env("EVENT", event)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GITHUB_OUTPUT", &output_file)
            .env(
                "SANDBOX_INPUTS",
                step["env"]["SANDBOX_INPUTS"].as_str().ok_or("inputs")?,
            )
            .output()?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).into_owned().into());
        }

        Ok(fs::read_to_string(output_file)?)
    }
}

/// Scripted GitHub answers for the retry step.
struct Retry {
    directory: TempDir,
    runs: Vec<Json>,
}

impl Retry {
    fn new() -> Result<Self, Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let gh = directory.path().join("bin/gh");
        fs::create_dir(directory.path().join("bin"))?;
        fs::write(&gh, GH_STUB)?;
        fs::set_permissions(&gh, fs::Permissions::from_mode(0o755))?;
        fs::write(
            directory.path().join("pulls.json"),
            json!([{"head": {"sha": "open-head"}}]).to_string(),
        )?;

        Ok(Self {
            directory,
            runs: Vec::new(),
        })
    }

    /// Adds a failed run whose macOS job has the ID `run` times ten.
    fn add_run(
        &mut self,
        run: u64,
        (event, commit, attempt): (&str, &str, u64),
        (conclusion, runner): (&str, u64),
    ) -> io::Result<()> {
        self.runs.push(json!({
            "id": run, "event": event, "head_sha": commit, "run_attempt": attempt,
        }));
        let jobs = json!({"jobs": [
            {"id": 1, "name": "ag-harness without default features",
             "conclusion": "success", "runner_id": 7},
            {"id": run * 10, "name": "Native sandbox (macOS)",
             "conclusion": conclusion, "runner_id": runner},
        ]});

        fs::write(self.path(&format!("jobs-{run}.json")), jobs.to_string())
    }

    fn run(&self) -> Result<Output, Box<dyn Error>> {
        fs::write(
            self.path("runs.json"),
            json!({"workflow_runs": self.runs}).to_string(),
        )?;
        let step = workflow_step(RETRY_WORKFLOW, "retry", "retry")?;
        let mut command = step_command(&step, self.directory.path())?;
        command
            .env_clear()
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.path("bin").display()),
            )
            .env("GITHUB_STEP_SUMMARY", self.path("summary"))
            .env("REPOSITORY", "fixture/project");
        for name in ["MACOS_JOB", "MAX_ATTEMPTS", "WINDOW_DAYS"] {
            command.env(name, step["env"][name].as_str().ok_or("step variable")?);
        }

        Ok(command.output()?)
    }

    /// Returns the arguments of each rerun request.
    fn reruns(&self) -> Vec<String> {
        fs::read_to_string(self.path("reruns"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }
}

#[test]
fn macos_job_runs_unless_the_decision_step_rules_it_out() -> Result<(), Box<dyn Error>> {
    // Arrange
    let workflow: Yaml = serde_yaml_ng::from_str(SANDBOX_WORKFLOW)?;

    // Act
    let native = &workflow["jobs"]["native"];

    // Assert
    assert_eq!(
        native["needs"],
        serde_yaml_ng::from_str::<Yaml>("[changes, merge-queue]")?
    );
    // `!cancelled()` keeps the job when `changes` or `merge-queue` fails, and
    // their empty outputs then ask for the job.
    assert_eq!(
        native["if"].as_str(),
        Some(
            "${{ !cancelled() && needs.changes.outputs.native != 'false' && \
             needs.merge-queue.outputs.native == '' }}"
        )
    );
    assert_eq!(
        workflow["jobs"]["changes"]["outputs"]["native"].as_str(),
        Some("${{ steps.inputs.outputs.native }}")
    );

    Ok(())
}

#[test]
fn only_a_newer_pull_request_revision_cancels_a_run() -> Result<(), Box<dyn Error>> {
    // Arrange
    let workflow: Yaml = serde_yaml_ng::from_str(SANDBOX_WORKFLOW)?;

    // Act
    let concurrency = &workflow["concurrency"];

    // Assert
    assert_eq!(
        concurrency["group"].as_str(),
        Some(
            "${{ github.workflow }}-${{ github.event_name == 'pull_request' && format('pr-{0}', \
             github.event.pull_request.number) || github.run_id }}"
        )
    );
    assert_eq!(
        concurrency["cancel-in-progress"].as_str(),
        Some("${{ github.event_name == 'pull_request' }}")
    );

    Ok(())
}

#[test]
fn queue_and_main_ask_for_a_runner_only_when_an_input_changed() -> Result<(), Box<dyn Error>> {
    for (path, expected) in [
        ("apps/testty/src/lib.rs", "native=false\n"),
        ("crates/ag-harness-cli/src/main.rs", "native=false\n"),
        ("docs/Cargo.toml", "native=false\n"),
        ("Cargo.lock", "native=true\n"),
        (".cargo/config.toml", "native=true\n"),
        (
            "crates/ag-harness/src/execution/launcher.rs",
            "native=true\n",
        ),
    ] {
        // Arrange
        let checkout = Checkout::new()?;
        checkout.commit(path)?;
        // A batch holds more than one commit; the last one changes no input.
        checkout.commit("notes.txt")?;

        for event in ["merge_group", "push"] {
            // Act
            let native = checkout.decide(event, &checkout.base)?;

            // Assert
            assert_eq!(native, expected, "{event}: {path}");
        }
    }

    Ok(())
}

#[test]
fn pull_request_asks_for_a_runner_only_when_it_changes_an_input() -> Result<(), Box<dyn Error>> {
    for (path, expected) in [
        ("docs/guide.md", "native=false\n"),
        ("crates/ag-harness/src/lib.rs", "native=true\n"),
    ] {
        // Arrange
        let checkout = Checkout::new()?;
        checkout.merge(path)?;

        // Act
        let native = checkout.decide("pull_request", "")?;

        // Assert
        assert_eq!(native, expected, "{path}");
    }

    Ok(())
}

#[test]
fn other_events_and_an_unreadable_base_ask_for_a_runner() -> Result<(), Box<dyn Error>> {
    // Arrange
    let checkout = Checkout::new()?;
    let missing = "0000000000000000000000000000000000000000";

    for (event, base) in [
        ("pull_request", ""),
        ("schedule", ""),
        ("workflow_dispatch", ""),
        ("push", missing),
        ("merge_group", ""),
    ] {
        // Act
        let native = checkout.decide(event, base)?;

        // Assert
        assert_eq!(native, "native=true\n", "{event}");
    }

    Ok(())
}

#[test]
fn retry_names_the_macos_job() -> Result<(), Box<dyn Error>> {
    // Arrange
    let workflow: Yaml = serde_yaml_ng::from_str(SANDBOX_WORKFLOW)?;

    // Act
    let step = workflow_step(RETRY_WORKFLOW, "retry", "retry")?;

    // Assert
    assert_eq!(
        step["env"]["MACOS_JOB"].as_str(),
        workflow["jobs"]["native"]["name"].as_str()
    );

    Ok(())
}

#[test]
fn retry_starts_only_jobs_that_never_got_a_runner() -> Result<(), Box<dyn Error>> {
    // Arrange
    let mut retry = Retry::new()?;
    retry.add_run(11, ("push", "main-a", 1), ("cancelled", 0))?;
    retry.add_run(12, ("schedule", "main-b", 3), ("cancelled", 0))?;
    retry.add_run(13, ("pull_request", "open-head", 1), ("cancelled", 0))?;
    retry.add_run(14, ("pull_request", "outdated-head", 1), ("cancelled", 0))?;
    retry.add_run(15, ("merge_group", "main-a", 1), ("cancelled", 0))?;
    retry.add_run(16, ("push", "main-c", 1), ("failure", 5))?;
    retry.add_run(17, ("push", "main-d", 1), ("cancelled", 5))?;
    retry.add_run(18, ("push", "main-e", 1), ("skipped", 0))?;
    retry.add_run(19, ("push", "main-f", 1), ("success", 5))?;

    // Act
    let output = retry.run()?;

    // Assert
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        retry.reruns(),
        [110, 120, 130]
            .map(|job| format!("api --method POST repos/fixture/project/actions/jobs/{job}/rerun"))
    );
    let url = "https://github.com/fixture/project/actions/runs";
    assert_eq!(
        fs::read_to_string(retry.path("summary"))?
            .lines()
            .skip(2)
            .collect::<Vec<_>>(),
        [
            format!("| {url}/11 | push | main-a | 1 | never got a runner, started again |"),
            format!("| {url}/12 | schedule | main-b | 3 | never got a runner, started again |"),
            format!(
                "| {url}/13 | pull_request | open-head | 1 | never got a runner, started again |"
            ),
            format!("| {url}/16 | push | main-c | 1 | ran and ended as failure, needs a fix |"),
            format!("| {url}/17 | push | main-d | 1 | ran and ended as cancelled, needs a fix |"),
        ]
    );
    let created = fs::read_to_string(retry.path("created"))?;
    assert!(created.starts_with("created=>=20"), "{created}");
    assert!(created.trim_end().ends_with('Z'), "{created}");

    Ok(())
}

#[test]
fn retry_succeeds_without_a_failed_run() -> Result<(), Box<dyn Error>> {
    // Arrange
    let retry = Retry::new()?;

    // Act
    let output = retry.run()?;

    // Assert
    assert!(output.status.success());
    assert_eq!(retry.reruns(), Vec::<String>::new());

    Ok(())
}

#[test]
fn retry_fails_when_a_job_cannot_be_started_again() -> Result<(), Box<dyn Error>> {
    // Arrange
    let mut retry = Retry::new()?;
    retry.add_run(21, ("push", "main-a", 50), ("cancelled", 0))?;
    retry.add_run(22, ("push", "main-b", 1), ("cancelled", 0))?;
    fs::write(retry.path("refuse-reruns"), "")?;

    // Act
    let output = retry.run()?;

    // Assert
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(
        retry.reruns(),
        ["api --method POST repos/fixture/project/actions/jobs/220/rerun"]
    );
    let stdout = String::from_utf8(output.stdout)?;
    let url = "https://github.com/fixture/project/actions/runs";
    for message in [
        format!("::error::{url}/21 never got a macOS runner in 50 attempts."),
        format!("::error::{url}/22 could not be started again."),
    ] {
        assert!(stdout.lines().any(|line| line == message), "{stdout}");
    }

    Ok(())
}

#[test]
fn retry_fails_when_github_cannot_list_the_runs() -> Result<(), Box<dyn Error>> {
    // Arrange
    let retry = Retry::new()?;
    fs::remove_file(retry.path("pulls.json"))?;

    // Act
    let output = retry.run()?;

    // Assert
    assert!(!output.status.success());
    assert_eq!(retry.reruns(), Vec::<String>::new());

    Ok(())
}
