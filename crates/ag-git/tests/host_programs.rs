//! `RealGitClient` runs no program that configuration names for hooks,
//! diffs, transports, or signature checks, whether the repository or the
//! user's global configuration names it.
//!
//! Every case builds a fixture whose configured programs append to a marker
//! file, runs the client's operations in a child process of this test binary
//! whose `HOME` is the fixture's, so the fixture's global configuration is
//! the only one Git reads, and then shows that plain Git does run the
//! program.

#![cfg(unix)]

use std::error::Error;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;
use std::{env, fs};

use ag_git::{
    CommitHookRunner, GitClient, GitError, GitFuture, HookOutput, RealGitClient, RebaseStepResult,
    RemoteAddresses, SessionPushExpectation, SquashMergeOutcome,
};
use tempfile::{TempDir, tempdir};

/// Fallible fixture result.
type TestResult<T> = Result<T, Box<dyn Error>>;

/// Variable that points the child process at its fixture.
const FIXTURE_VARIABLE: &str = "AG_GIT_HOST_PROGRAMS_FIXTURE";

/// Variable that names the operations the child process runs.
const ROUTE_VARIABLE: &str = "AG_GIT_HOST_PROGRAMS_ROUTE";

/// The test the child process runs.
const CHILD_TEST: &str = "client_operations_in_the_fixture_environment";

/// Hook events the client's operations reach.
const HOOK_EVENTS: [&str; 9] = [
    "post-checkout",
    "post-commit",
    "post-index-change",
    "post-merge",
    "post-rewrite",
    "pre-push",
    "pre-rebase",
    "prepare-commit-msg",
    "reference-transaction",
];

/// First Git release that runs hooks defined in configuration.
const CONFIGURATION_HOOKS_SINCE: (u32, u32) = (2, 54);

#[test]
fn hooks_the_repository_configuration_defines_never_run() -> TestResult<()> {
    // Arrange
    let Some((_root, fixture)) = Fixture::for_configuration_hooks()? else {
        return Ok(());
    };
    let repository_config = fixture.local().join(".git/config");
    fixture.define_hooks(&repository_config)?;

    // Act
    fixture.run_client("hooks")?;
    let client_marks = fixture.marks();

    // Assert
    assert_eq!(client_marks, "", "host Git ran a configured hook");
    fixture.git(
        &fixture.local(),
        &["commit", "-q", "--allow-empty", "-m", "plain"],
    )?;
    assert!(fixture.marks().contains("hook"), "plain Git ran no hook");

    Ok(())
}

#[test]
fn hooks_the_global_configuration_includes_never_run() -> TestResult<()> {
    // Arrange
    let Some((_root, fixture)) = Fixture::for_configuration_hooks()? else {
        return Ok(());
    };
    let included = fixture.home().join("hooks.cfg");
    fixture.define_hooks(&included)?;
    fixture.git(
        &fixture.root,
        &[
            "config",
            "--file",
            &fixture.home().join(".gitconfig").to_string_lossy(),
            "include.path",
            "hooks.cfg",
        ],
    )?;

    // Act
    fixture.run_client("hooks")?;
    let client_marks = fixture.marks();

    // Assert: the push to the local `origin` starts `git receive-pack` in
    // that repository, which Git gives none of the command's configuration,
    // so the remote's own hooks run there, as they would for any push.
    let remote_side = format!("hook {}", fixture.origin().display());
    let in_session_repositories = client_marks
        .lines()
        .filter(|mark| *mark != remote_side)
        .collect::<Vec<_>>();
    assert_eq!(
        in_session_repositories,
        Vec::<&str>::new(),
        "host Git ran a configured hook"
    );
    fixture.git(
        &fixture.local(),
        &["commit", "-q", "--allow-empty", "-m", "plain"],
    )?;
    let local_side = format!("hook {}", fixture.local().display());
    assert!(
        fixture.marks().lines().any(|mark| mark == local_side),
        "plain Git ran no hook"
    );

    Ok(())
}

#[test]
fn hooks_a_conditional_include_defines_for_linked_worktrees_never_run() -> TestResult<()> {
    // Arrange: the hooks apply only to linked worktrees, so a command in the
    // main checkout does not read them, while `git worktree add` checks out
    // the new worktree through a Git process that does.
    let Some((_root, fixture)) = Fixture::for_configuration_hooks()? else {
        return Ok(());
    };
    let included = fixture.home().join("worktree-hooks.cfg");
    fixture.define_hooks(&included)?;
    let condition = format!(
        "includeIf.gitdir:{}/.git/worktrees/**.path",
        fixture.local().display()
    );
    fixture.git(
        &fixture.root,
        &[
            "config",
            "--file",
            &fixture.home().join(".gitconfig").to_string_lossy(),
            &condition,
            "worktree-hooks.cfg",
        ],
    )?;

    // Act
    fixture.run_client("hooks")?;
    let client_marks = fixture.marks();

    // Assert
    assert_eq!(client_marks, "", "host Git ran a configured hook");
    fixture.git(
        &fixture.worktree(),
        &["commit", "-q", "--allow-empty", "-m", "plain"],
    )?;
    assert!(fixture.marks().contains("hook"), "plain Git ran no hook");

    Ok(())
}

#[test]
fn diff_programs_the_repository_configures_never_run() -> TestResult<()> {
    // Arrange
    let (_root, fixture) = Fixture::create()?;
    let textconv = fixture.program("textconv", "cat \"$1\"")?;
    let command = fixture.program("diff-command", "exit 0")?;
    let external = fixture.program("external-diff", "exit 0")?;
    for (key, value) in [
        ("diff.evil.textconv", &textconv),
        ("diff.evil.command", &command),
        ("diff.external", &external),
    ] {
        fixture.git(&fixture.local(), &["config", key, &value.to_string_lossy()])?;
    }
    fs::write(
        fixture.local().join(".git/info/attributes"),
        "* diff=evil\n",
    )?;

    // Act
    fixture.run_client("diff")?;
    let client_marks = fixture.marks();

    // Assert
    assert_eq!(client_marks, "", "host Git ran a configured diff program");
    fixture.git(&fixture.local(), &["diff", "main~1..main"])?;
    assert!(
        fixture.marks().contains("diff-command"),
        "plain Git ran no diff program"
    );
    fixture.git(&fixture.local(), &["diff", "--no-ext-diff", "main~1..main"])?;
    assert!(
        fixture.marks().contains("textconv"),
        "plain Git converted no text"
    );

    Ok(())
}

#[test]
fn transport_programs_the_repository_configures_never_run() -> TestResult<()> {
    // Arrange
    let (_root, fixture) = Fixture::create()?;
    let upload_pack = fixture.program("upload-pack", "exec git-upload-pack \"$@\"")?;
    let receive_pack = fixture.program("receive-pack", "exec git-receive-pack \"$@\"")?;
    fixture.git(
        &fixture.local(),
        &[
            "config",
            "remote.origin.uploadpack",
            &upload_pack.to_string_lossy(),
        ],
    )?;
    fixture.git(
        &fixture.local(),
        &[
            "config",
            "remote.origin.receivepack",
            &receive_pack.to_string_lossy(),
        ],
    )?;
    // With `fetch.all`, a fetch without a remote starts one Git process for
    // each remote.
    let origin = fixture.origin();
    fixture.git(
        &fixture.local(),
        &["remote", "add", "mirror", &origin.to_string_lossy()],
    )?;
    fixture.git(
        &fixture.local(),
        &[
            "config",
            "remote.mirror.uploadpack",
            &upload_pack.to_string_lossy(),
        ],
    )?;
    fixture.git(&fixture.local(), &["config", "fetch.all", "true"])?;

    // Act
    fixture.run_client("transport")?;
    let client_marks = fixture.marks();

    // Assert
    assert_eq!(
        client_marks, "",
        "host Git ran a configured transport program"
    );
    fixture.git(&fixture.local(), &["fetch", "-q", "origin"])?;
    assert!(
        fixture.marks().contains("upload-pack"),
        "plain Git ran no transport program"
    );

    Ok(())
}

#[test]
fn a_missing_object_fetches_nothing_through_the_repository_transport() -> TestResult<()> {
    // Arrange
    let (_root, fixture) = Fixture::create()?;
    fixture.git(
        &fixture.origin(),
        &["config", "uploadpack.allowFilter", "true"],
    )?;
    let origin_url = format!("file://{}", fixture.origin().display());
    fixture.git(
        &fixture.root,
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-checkout",
            &origin_url,
            "partial",
        ],
    )?;
    let upload_pack = fixture.program("upload-pack", "exec git-upload-pack \"$@\"")?;
    fixture.git(
        &fixture.partial(),
        &[
            "config",
            "remote.origin.uploadpack",
            &upload_pack.to_string_lossy(),
        ],
    )?;

    // Act
    fixture.run_client("lazy-fetch")?;
    let client_marks = fixture.marks();

    // Assert
    assert_eq!(
        client_marks, "",
        "host Git fetched through the repository's program"
    );
    fixture.git(
        &fixture.partial(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "plain",
            "../plain",
            "origin/main",
        ],
    )?;
    assert!(
        fixture.marks().contains("upload-pack"),
        "plain Git fetched nothing"
    );

    Ok(())
}

#[test]
fn logs_never_check_signatures_with_the_repository_program() -> TestResult<()> {
    // Arrange
    let (_root, fixture) = Fixture::create()?;
    let gpg = fixture.program("gpg", "cat >/dev/null; exit 0")?;
    fixture.sign_session_commit()?;
    fixture.git(&fixture.local(), &["config", "log.showSignature", "true"])?;
    fixture.git(
        &fixture.local(),
        &["config", "gpg.program", &gpg.to_string_lossy()],
    )?;

    // Act
    fixture.run_client("signature")?;
    let client_marks = fixture.marks();

    // Assert
    assert_eq!(client_marks, "", "host Git ran the signing program");
    fixture.git(&fixture.worktree(), &["log", "-1"])?;
    assert!(
        fixture.marks().contains("gpg"),
        "plain Git checked no signature"
    );

    Ok(())
}

/// Runs the client operations of one case in the fixture's environment; it
/// does nothing unless a case starts it.
#[tokio::test]
async fn client_operations_in_the_fixture_environment() -> TestResult<()> {
    // Arrange
    let (Some(root), Ok(route)) = (env::var_os(FIXTURE_VARIABLE), env::var(ROUTE_VARIABLE)) else {
        return Ok(());
    };
    let fixture = Fixture {
        root: PathBuf::from(root),
    };
    let client = RealGitClient;

    // Act & Assert
    match route.as_str() {
        "hooks" => hook_operations(&client, &fixture).await,
        "diff" => diff_operations(&client, &fixture).await,
        "transport" => transport_operations(&client, &fixture).await,
        "lazy-fetch" => lazy_fetch_operations(&client, &fixture).await,
        "signature" => signature_operations(&client, &fixture).await,
        other => Err(format!("unknown route {other}").into()),
    }
}

/// Stages, commits, rebases, fetches, pushes, adds and removes a worktree,
/// deletes a branch, and squash merges: every event of [`HOOK_EVENTS`].
async fn hook_operations(client: &RealGitClient, fixture: &Fixture) -> TestResult<()> {
    fs::write(fixture.worktree().join("turn.txt"), "turn\n")?;
    client.stage_all(fixture.worktree()).await?;
    client
        .commit_all(fixture.worktree(), "Turn".to_string(), accepting_hooks())
        .await?;
    let rebase = client
        .rebase_start(fixture.worktree(), "main".to_string())
        .await?;
    assert_eq!(rebase, RebaseStepResult::Completed);
    let turn = client.head_hash(fixture.worktree()).await?;
    fs::write(fixture.worktree().join("second-turn.txt"), "second\n")?;
    client.stage_all(fixture.worktree()).await?;
    client
        .commit_all(
            fixture.worktree(),
            "Second turn".to_string(),
            accepting_hooks(),
        )
        .await?;
    let main = client
        .ref_hash(fixture.worktree(), "main".to_string())
        .await?;
    let rebase_onto = client
        .rebase_onto_start(fixture.worktree(), main, turn)
        .await?;
    assert_eq!(rebase_onto, RebaseStepResult::Completed);
    client
        .fetch_remote(fixture.local(), fixture.recorded().fetch_url)
        .await?;
    client
        .push_session_branch(
            fixture.worktree(),
            fixture.git_dir(),
            fixture.recorded(),
            "wt/sess".to_string(),
            SessionPushExpectation::Absent,
        )
        .await?;
    let second = fixture.root.join("second");
    client
        .create_worktree(
            fixture.local(),
            second.clone(),
            "wt/second".to_string(),
            "main".to_string(),
        )
        .await?;
    client.remove_worktree(second).await?;
    client
        .delete_branch(fixture.local(), "wt/second".to_string())
        .await?;
    let merge = client
        .squash_merge(
            fixture.local(),
            "wt/sess".to_string(),
            "main".to_string(),
            "Squash".to_string(),
            accepting_hooks(),
        )
        .await?;
    assert_eq!(merge, SquashMergeOutcome::Committed);

    Ok(())
}

/// Reads the squash-merge preview and squash merges.
async fn diff_operations(client: &RealGitClient, fixture: &Fixture) -> TestResult<()> {
    let diff = client
        .squash_merge_diff(fixture.local(), "wt/sess".to_string(), "main".to_string())
        .await?;
    assert!(diff.contains("session.txt"), "{diff}");
    let merge = client
        .squash_merge(
            fixture.local(),
            "wt/sess".to_string(),
            "main".to_string(),
            "Squash".to_string(),
            accepting_hooks(),
        )
        .await?;
    assert_eq!(merge, SquashMergeOutcome::Committed);

    Ok(())
}

/// Fetches, looks up a remote branch, pushes, pulls, and pushes again.
async fn transport_operations(client: &RealGitClient, fixture: &Fixture) -> TestResult<()> {
    client
        .fetch_remote(fixture.local(), fixture.recorded().fetch_url)
        .await?;
    let exists = client
        .remote_branch_exists(
            fixture.git_dir(),
            fixture.recorded().fetch_url,
            "wt/sess".to_string(),
        )
        .await?;
    assert!(!exists);
    client
        .push_session_branch(
            fixture.worktree(),
            fixture.git_dir(),
            fixture.recorded(),
            "wt/sess".to_string(),
            SessionPushExpectation::Absent,
        )
        .await?;
    client
        .pull_rebase(fixture.local(), fixture.recorded().fetch_url)
        .await?;
    fs::write(fixture.local().join("local.txt"), "local\n")?;
    client
        .commit_all(fixture.local(), "Local".to_string(), accepting_hooks())
        .await?;
    client
        .push_current_branch(fixture.local(), fixture.recorded().push_urls)
        .await?;

    Ok(())
}

/// Adds a worktree in a partial clone whose files have no objects.
async fn lazy_fetch_operations(client: &RealGitClient, fixture: &Fixture) -> TestResult<()> {
    let result = client
        .create_worktree(
            fixture.partial(),
            fixture.root.join("lazy"),
            "wt/lazy".to_string(),
            "origin/main".to_string(),
        )
        .await;
    assert!(result.is_err(), "a missing object was fetched: {result:?}");

    Ok(())
}

/// Reads the signed session commit's message.
async fn signature_operations(client: &RealGitClient, fixture: &Fixture) -> TestResult<()> {
    let message = client.head_commit_message(fixture.worktree()).await?;
    let messages = client
        .commit_messages_since(fixture.worktree(), "main".to_string())
        .await?;
    assert_eq!(message.as_deref().map(str::trim), Some("Session"));
    assert_eq!(
        messages
            .iter()
            .map(|message| message.trim())
            .collect::<Vec<_>>(),
        ["Session"]
    );

    Ok(())
}

/// A hook runner whose `pre-commit` hook accepts every commit.
fn accepting_hooks() -> Arc<dyn CommitHookRunner> {
    Arc::new(AcceptingHooks)
}

/// Hook runner whose `pre-commit` hook accepts every commit.
struct AcceptingHooks;

impl CommitHookRunner for AcceptingHooks {
    fn run_pre_commit(&self, _repo_path: PathBuf) -> GitFuture<Result<HookOutput, GitError>> {
        Box::pin(async {
            Ok(HookOutput {
                output: String::new(),
                success: true,
            })
        })
    }
}

/// A bare `origin`, a `local` checkout on `main` that tracks it, and a
/// linked worktree `wt` on `wt/sess` with one session commit, while `main`
/// has moved on.
struct Fixture {
    root: PathBuf,
}

impl Fixture {
    /// Builds the fixture under a new temporary directory.
    fn create() -> TestResult<(TempDir, Self)> {
        let directory = tempdir()?;
        let fixture = Self {
            root: fs::canonicalize(directory.path())?,
        };
        fs::create_dir_all(fixture.home())?;
        fs::create_dir_all(fixture.root.join("bin"))?;
        fs::create_dir_all(fixture.local())?;
        fs::write(
            fixture.home().join(".gitconfig"),
            "[user]\n\tname = Test User\n\temail = test@example.com\n[init]\n\tdefaultBranch = \
             main\n",
        )?;
        fixture.git(&fixture.root, &["init", "-q", "--bare", "origin.git"])?;
        let local = fixture.local();
        fixture.git(&local, &["init", "-q"])?;
        fs::write(local.join("file.txt"), "base\n")?;
        fixture.git(&local, &["add", "file.txt"])?;
        fixture.git(&local, &["commit", "-q", "-m", "Base"])?;
        fixture.git(
            &local,
            &[
                "remote",
                "add",
                "origin",
                &fixture.origin().to_string_lossy(),
            ],
        )?;
        fixture.git(&local, &["push", "-q", "-u", "origin", "main"])?;
        fixture.git(
            &local,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "wt/sess",
                &fixture.worktree().to_string_lossy(),
                "main",
            ],
        )?;
        fs::write(fixture.worktree().join("session.txt"), "session\n")?;
        fixture.git(&fixture.worktree(), &["add", "session.txt"])?;
        fixture.git(&fixture.worktree(), &["commit", "-q", "-m", "Session"])?;
        fs::write(local.join("upstream.txt"), "upstream\n")?;
        fixture.git(&local, &["add", "upstream.txt"])?;
        fixture.git(&local, &["commit", "-q", "-m", "Upstream"])?;
        fixture.git(&local, &["push", "-q", "origin", "main"])?;

        Ok((directory, fixture))
    }

    /// Builds the fixture when the host Git runs configuration hooks, and
    /// says why the case is skipped otherwise.
    fn for_configuration_hooks() -> TestResult<Option<(TempDir, Self)>> {
        let output = Command::new("git").arg("version").output()?;
        let version = String::from_utf8(output.stdout)?;
        if git_version(&version).is_none_or(|found| found < CONFIGURATION_HOOKS_SINCE) {
            // CI must run these cases; only a local Git may be too old.
            if env::var_os("CI").is_some() {
                return Err(format!(
                    "hooks defined in configuration need Git 2.54 or later; CI has `{}`",
                    version.trim()
                )
                .into());
            }
            let _ = writeln!(
                io::stderr().lock(),
                "skipped: hooks defined in configuration need Git 2.54 or later; the host has `{}`",
                version.trim()
            );

            return Ok(None);
        }

        Self::create().map(Some)
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn local(&self) -> PathBuf {
        self.root.join("local")
    }

    fn origin(&self) -> PathBuf {
        self.root.join("origin.git")
    }

    fn partial(&self) -> PathBuf {
        self.root.join("partial")
    }

    /// The common Git directory of `local`, as the host records it.
    fn git_dir(&self) -> PathBuf {
        self.local().join(".git")
    }

    /// The addresses of `origin` as the host records them.
    fn recorded(&self) -> RemoteAddresses {
        let origin = self.origin().to_string_lossy().into_owned();

        RemoteAddresses {
            fetch_url: origin.clone(),
            push_urls: vec![origin],
        }
    }

    fn worktree(&self) -> PathBuf {
        self.root.join("wt")
    }

    fn marker(&self) -> PathBuf {
        self.root.join("marker")
    }

    /// What the configured programs recorded, empty when none ran.
    fn marks(&self) -> String {
        fs::read_to_string(self.marker()).unwrap_or_default()
    }

    /// Writes an executable `bin/<name>` that records its name and working
    /// directory, then runs `body`.
    fn program(&self, name: &str, body: &str) -> TestResult<PathBuf> {
        let path = self.root.join("bin").join(name);
        fs::write(
            &path,
            format!(
                "#!/bin/sh\nprintf '%s %s\\n' '{name}' \"$PWD\" >> '{}'\n{body}\n",
                self.marker().display()
            ),
        )?;
        let mut permissions = fs::metadata(&path)?.permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions)?;

        Ok(path)
    }

    /// Defines, in the configuration file `file`, one hook for every event
    /// in [`HOOK_EVENTS`].
    fn define_hooks(&self, file: &Path) -> TestResult<()> {
        let hook = self.program("hook", "exit 0")?;
        let file = file.to_string_lossy();
        for event in HOOK_EVENTS {
            self.git(
                &self.root,
                &[
                    "config",
                    "--file",
                    &file,
                    "--add",
                    "hook.marker.event",
                    event,
                ],
            )?;
        }
        self.git(
            &self.root,
            &[
                "config",
                "--file",
                &file,
                "hook.marker.command",
                &format!("'{}'", hook.display()),
            ],
        )?;

        Ok(())
    }

    /// Replaces the session commit with one that carries a signature.
    fn sign_session_commit(&self) -> TestResult<()> {
        let commit = self.git(&self.worktree(), &["cat-file", "commit", "HEAD"])?;
        let (headers, message) = commit
            .split_once("\n\n")
            .ok_or("a commit without a message")?;
        let signed = format!(
            "{headers}\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n ZmFrZQ==\n -----END PGP \
             SIGNATURE-----\n\n{message}\n"
        );
        let signed_path = self.root.join("signed-commit");
        fs::write(&signed_path, signed)?;
        let object = self.git(
            &self.worktree(),
            &[
                "hash-object",
                "-t",
                "commit",
                "-w",
                &signed_path.to_string_lossy(),
            ],
        )?;
        self.git(
            &self.worktree(),
            &["update-ref", "refs/heads/wt/sess", &object],
        )?;

        Ok(())
    }

    /// Runs the client operations of `route` in a child process whose
    /// global configuration is the fixture's.
    fn run_client(&self, route: &str) -> TestResult<()> {
        let output = self
            .environment(Command::new(env::current_exe()?))
            .args([CHILD_TEST, "--exact", "--nocapture"])
            .env(FIXTURE_VARIABLE, &self.root)
            .env(ROUTE_VARIABLE, route)
            .output()?;
        if !output.status.success() {
            return Err(failure("client operations", &output).into());
        }

        Ok(())
    }

    /// Runs plain Git in `directory` with the fixture's configuration and
    /// returns its trimmed standard output.
    fn git(&self, directory: &Path, arguments: &[&str]) -> TestResult<String> {
        let output = self
            .environment(Command::new("git"))
            .args(arguments)
            .current_dir(directory)
            .output()?;
        if !output.status.success() {
            return Err(failure(&format!("git {arguments:?}"), &output).into());
        }

        Ok(String::from_utf8(output.stdout)?.trim().to_string())
    }

    /// Gives `command` the fixture's home and no other configuration file.
    fn environment(&self, mut command: Command) -> Command {
        command
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env_remove("GIT_CONFIG_GLOBAL")
            .env_remove("GIT_CONFIG_PARAMETERS")
            .env_remove("GIT_CONFIG_COUNT");

        command
    }
}

/// Describes a failed process with its output.
fn failure(what: &str, output: &Output) -> String {
    format!(
        "{what} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// Parses the major and minor version from `git version` output.
fn git_version(output: &str) -> Option<(u32, u32)> {
    let version = output.trim().strip_prefix("git version ")?;
    let mut parts = version.split(['.', ' ']);
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;

    Some((major, minor))
}
