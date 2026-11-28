//! Native sandbox coding-agent grants: full-disk reads with hidden paths and
//! the built-in credential denials, writable roots outside the workspace,
//! the Unix-socket allowlist, approved commands excluded from the sandbox,
//! and the advisory denial note.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ag_harness::approval::{ApprovalHandler, ApprovalRequest, Decision};
use ag_harness::bash::BashConfig;
use ag_harness::recovery::ExecutionIdentity;
use ag_harness::sandbox::{IfUnavailable, Sandbox};
use ag_harness::tool::{ToolEffects, ToolSet};
use ag_harness::{Harness, Repository, TurnOptions};
use async_trait::async_trait;
use serde_json::Value;
use tempfile::TempDir;

use super::fixture::{ShellModel, Workspace, schema, with_runtime};
use crate::context_budget_fixture::unbounded_context_budget;

/// A workspace beside an outside tree holding a readable file, hidden
/// paths, a writable root, and a directory no grant covers.
struct Outside {
    directory: TempDir,
}

impl Outside {
    fn new() -> Self {
        let directory = tempfile::tempdir().expect("outside tree");
        let root = directory.path();
        std::fs::write(root.join("readable"), "readable-value").expect("readable file");
        std::fs::create_dir(root.join("secret")).expect("hidden directory");
        std::fs::write(root.join("secret/key"), "secret-value").expect("hidden key");
        std::fs::write(root.join("secret-file"), "secret-value").expect("hidden file");
        std::fs::create_dir(root.join("cache")).expect("writable root");
        std::fs::create_dir(root.join("elsewhere")).expect("ungranted directory");

        Self { directory }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory
            .path()
            .canonicalize()
            .expect("canonical outside tree")
            .join(name)
    }
}

/// Returns a configuration reading the whole disk, writing the workspace's
/// `output`, and granting what `grant` adds.
fn configuration(
    workspace: &Workspace,
    grant: impl FnOnce(BashConfig) -> BashConfig,
) -> TurnOptions {
    let configuration = BashConfig::new(
        workspace.launcher(),
        "/bin/bash".into(),
        "coding-v1".into(),
        Duration::from_secs(10),
        4096,
    )
    .expect("configuration")
    .with_host_information()
    .with_full_disk_read()
    .expect("full-disk read")
    .with_environment("PATH".into(), "/usr/bin:/bin".into())
    .expect("PATH")
    .with_write("output".into())
    .expect("write grant");

    TurnOptions::from_output(schema())
        .with_tools(ToolSet::empty().with_bash())
        .with_bash(grant(with_runtime(configuration, &[])))
}

/// Runs `command` as one turn and returns the `bash` result.
async fn run(harness: &Harness, command: &str, options: &TurnOptions) -> Value {
    harness
        .turn(command, options.clone())
        .await
        .expect("turn")
        .into_output()
}

fn quoted(path: &Path) -> String {
    format!("'{}'", path.display())
}

#[tokio::test]
async fn native_full_disk_read_hides_hidden_paths_and_writes_only_writable_roots() {
    // Arrange
    let workspace = Workspace::new();
    let outside = Outside::new();
    let options = configuration(&workspace, |configuration| {
        configuration
            .with_hidden_path(outside.path("secret"))
            .expect("hidden directory")
            .with_hidden_path(outside.path("secret-file"))
            .expect("hidden file")
            .with_hidden_path(outside.path("later"))
            .expect("hidden path missing at launch")
            .with_writable_root(outside.path("cache"))
            .expect("writable root")
    });
    let harness = workspace.harness();

    // Act
    let read = run(
        &harness,
        &format!("cat {}", quoted(&outside.path("readable"))),
        &options,
    )
    .await;
    let cached = run(
        &harness,
        &format!("printf cached > {}", quoted(&outside.path("cache/entry"))),
        &options,
    )
    .await;
    let escaped = run(
        &harness,
        &format!("printf x > {}", quoted(&outside.path("elsewhere/escaped"))),
        &options,
    )
    .await;
    let hidden = run(
        &harness,
        &format!(
            "cat {readable}; echo; cat {key}; echo \"key=$?\"; cat {file}; echo \"file=$?\"; ls \
             -A {secret}; echo \"list=$?\"; printf x > {new}; echo \"write=$?\"",
            readable = quoted(&outside.path("readable")),
            key = quoted(&outside.path("secret/key")),
            file = quoted(&outside.path("secret-file")),
            secret = quoted(&outside.path("secret")),
            new = quoted(&outside.path("secret/new")),
        ),
        &options,
    )
    .await;
    // A path hidden while missing stays hidden once it appears.
    std::fs::write(outside.path("later"), "secret-value").expect("later secret");
    let later = run(
        &harness,
        &format!("cat {}", quoted(&outside.path("later"))),
        &options,
    )
    .await;

    // Assert
    assert_eq!(read["exit_code"], 0, "{read}");
    assert_eq!(read["stdout"], "readable-value");
    assert_eq!(cached["exit_code"], 0, "{cached}");
    assert_eq!(
        std::fs::read_to_string(outside.path("cache/entry")).expect("cache entry"),
        "cached"
    );
    assert_ne!(escaped["exit_code"], 0, "{escaped}");
    assert!(
        escaped["sandbox"]
            .as_str()
            .is_some_and(|note| note.contains("If the sandbox caused it")),
        "{escaped}"
    );
    assert!(!outside.path("elsewhere/escaped").exists());
    // The control read works in the same command; the hidden directory
    // reads as missing on macOS and as empty on Linux, its key cannot be
    // read, nothing can be written into it, and the hidden file cannot be
    // read.
    let stdout = hidden["stdout"].as_str().expect("stdout");
    assert!(stdout.starts_with("readable-value\n"), "{hidden}");
    assert!(!stdout.contains("secret-value"), "{hidden}");
    assert!(stdout.contains("key=1"), "{hidden}");
    assert!(stdout.contains("write=1"), "{hidden}");
    // Linux mounts the empty device without device access over the file.
    assert!(stdout.contains("file=1"), "{hidden}");
    let listed = if cfg!(target_os = "macos") {
        "list=1"
    } else {
        "list=0"
    };
    assert!(stdout.contains(listed), "{hidden}");
    assert!(!outside.path("secret/new").exists());
    assert!(
        !later["stdout"]
            .as_str()
            .expect("stdout")
            .contains("secret-value"),
        "{later}"
    );
    workspace.assert_launcher_profiles();
}

/// The login keychain stays unreadable under full-disk reads, without any
/// hidden path the host names.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn native_full_disk_read_never_exposes_the_keychain() {
    // Arrange
    let workspace = Workspace::new();
    let keychains = std::env::home_dir()
        .expect("home directory")
        .join("Library/Keychains");
    let options = configuration(&workspace, BashConfig::with_network);

    // Act
    let listed = run(
        &workspace.harness(),
        &format!("ls {} >/dev/null", quoted(&keychains)),
        &options,
    )
    .await;

    // Assert
    assert_ne!(listed["exit_code"], 0, "{listed}");
    assert!(
        listed["stderr"]
            .as_str()
            .expect("stderr")
            .contains("Operation not permitted"),
        "{listed}"
    );
}

#[tokio::test]
async fn native_hidden_paths_inside_writable_directories_are_refused() {
    // Arrange
    let workspace = Workspace::new();
    std::fs::write(workspace.path().join("output/secret"), "secret-value").expect("secret");
    let options = configuration(&workspace, |configuration| {
        configuration
            .with_hidden_path(workspace.path().join("output/secret"))
            .expect("hidden path")
    });

    // Act
    // Renaming `output` would otherwise reveal the hidden file.
    let result = workspace
        .harness()
        .turn("mv output moved && cat moved/secret", options)
        .await;

    // Assert
    assert!(result.is_err(), "{result:?}");
    assert!(workspace.path().join("output/secret").exists());
}

#[tokio::test]
async fn native_host_cache_directories_cannot_be_removed_renamed_or_replaced() {
    // Arrange
    let workspace = Workspace::new();
    let outside = Outside::new();
    let cache = outside.path("npm");
    std::fs::create_dir_all(cache.join("kept")).expect("cache directory");
    let options = configuration(&workspace, |configuration| {
        configuration
            .with_host_cache_directory(cache.clone())
            .expect("host cache")
    });
    let probe = format!(
        "cd {parent}; printf entry > npm/entry && rm npm/entry && mkdir npm/made && rmdir \
         npm/made && echo inside; rmdir npm/kept; rmdir npm 2>/dev/null; echo \"rmdir=$?\"; perl \
         -e 'rename($ARGV[0], $ARGV[1]) or exit 1' npm {writable}/moved; echo \"move-out=$?\"; \
         mkdir {writable}/other && perl -e 'rename($ARGV[0], $ARGV[1]) or exit 1' \
         {writable}/other npm; echo \"move-onto=$?\"",
        parent = quoted(&outside.path("")),
        writable = quoted(&workspace.path().join("output")),
    );

    // Act
    let result = run(&workspace.harness(), &probe, &options).await;

    // Assert
    let stdout = result["stdout"].as_str().expect("stdout");
    for expected in ["inside", "rmdir=1", "move-out=1", "move-onto=1"] {
        assert!(stdout.contains(expected), "{expected}: {result}");
    }
    assert!(cache.is_dir() && !cache.is_symlink());
    assert!(!workspace.path().join("output/moved").exists());
}

#[tokio::test]
async fn native_host_caches_share_only_the_cache_and_its_lock() {
    // Arrange
    let workspace = Workspace::new();
    let outside = Outside::new();
    let cargo = outside.path("cargo");
    for directory in ["registry", "bin"] {
        std::fs::create_dir_all(cargo.join(directory)).expect("Cargo directory");
    }
    for file in [".package-cache", "config.toml", "credentials.toml"] {
        std::fs::write(cargo.join(file), "").expect("Cargo file");
    }
    let shared = configuration(&workspace, |configuration| {
        configuration
            .with_host_cache_directory(cargo.join("registry"))
            .expect("host cache")
            .with_host_cache_file(cargo.join(".package-cache"))
            .expect("host cache lock")
    });
    let isolated = configuration(&workspace, |configuration| configuration);
    let harness = workspace.harness();
    let probe = format!(
        "cd {cargo}; printf cached > registry/entry; echo \"registry=$?\"; perl -e 'open(my $f, \
         \"+<\", $ARGV[0]) or exit 2; flock($f, 2) or exit 3; print $f \"locked\" or exit 4; \
         close($f) or exit 5' .package-cache; echo \"lock=$?\"; printf x > bin/cargo-planted; \
         echo \"bin=$?\"; printf x >> config.toml; echo \"config=$?\"; printf x >> \
         credentials.toml; echo \"credentials=$?\"; rm -f .package-cache; echo \"remove=$?\"",
        cargo = quoted(&cargo)
    );

    // Act
    let granted = run(&harness, &probe, &shared).await;
    let denied = run(
        &harness,
        &format!(
            "printf x > {}; echo \"registry=$?\"",
            quoted(&cargo.join("registry/isolated"))
        ),
        &isolated,
    )
    .await;

    // Assert
    let stdout = granted["stdout"].as_str().expect("stdout");
    for expected in [
        "registry=0",
        "lock=0",
        "bin=1",
        "config=1",
        "credentials=1",
        "remove=1",
    ] {
        assert!(stdout.contains(expected), "{expected}: {granted}");
    }
    assert_eq!(
        std::fs::read_to_string(cargo.join("registry/entry")).expect("cache entry"),
        "cached"
    );
    assert_eq!(
        std::fs::read_to_string(cargo.join(".package-cache")).expect("lock file"),
        "locked"
    );
    assert!(!cargo.join("bin/cargo-planted").exists());
    assert_eq!(
        std::fs::read_to_string(cargo.join("config.toml")).expect("configuration"),
        ""
    );
    assert!(
        denied["stdout"]
            .as_str()
            .is_some_and(|stdout| stdout.contains("registry=1")),
        "{denied}"
    );
    assert!(!cargo.join("registry/isolated").exists());
}

/// Approves every call, with `decision` for calls marked to leave the
/// sandbox, and records the effects and command it was asked about.
struct Approver {
    decision: Decision,
    requests: Mutex<Vec<(ToolEffects, Option<Vec<String>>)>>,
}

impl Approver {
    fn new(decision: Decision) -> Arc<Self> {
        Arc::new(Self {
            decision,
            requests: Mutex::default(),
        })
    }
}

#[async_trait]
impl ApprovalHandler for Approver {
    async fn decide(&self, request: &ApprovalRequest) -> Decision {
        self.requests
            .lock()
            .expect("approvals")
            .push((request.effects, request.command.clone()));

        if request.effects == ToolEffects::ExecutesUnsandboxed {
            self.decision.clone()
        } else {
            Decision::Allow
        }
    }
}

/// Returns a harness for `workspace` whose approval handler is `approver`.
fn approving_harness(workspace: &Workspace, approver: Arc<Approver>) -> Harness {
    Harness::builder()
        .model(Arc::new(ShellModel))
        .context_budget(unbounded_context_budget())
        .repository(Repository::new(workspace.path(), "/usr/bin/git").expect("repository"))
        .execution_identity(ExecutionIdentity::new("native-shell", "1").expect("identity"))
        .sandbox(Sandbox::Native {
            if_unavailable: IfUnavailable::Refuse,
        })
        .approval(approver)
        .build()
        .expect("harness")
}

#[tokio::test]
async fn native_excluded_commands_leave_the_sandbox_only_when_explicitly_approved() {
    // Arrange
    let workspace = Workspace::new();
    let outside = Outside::new();
    let options = configuration(&workspace, |configuration| {
        configuration
            .with_excluded_command("/usr/bin/touch".into())
            .expect("excluded command")
    });
    let explicit = Approver::new(Decision::AllowUnsandboxed);
    let plain = Approver::new(Decision::Allow);
    // Excluded commands are plain words: no quotes, which the temporary
    // paths do not need.
    let touch = |name: &str| format!("touch {}", outside.path(name).display());

    // Act
    let approved = run(
        &approving_harness(&workspace, explicit.clone()),
        &touch("elsewhere/approved"),
        &options,
    )
    .await;
    let allowed = run(
        &approving_harness(&workspace, plain.clone()),
        &touch("elsewhere/allowed"),
        &options,
    )
    .await;
    let unapproved = run(
        &workspace.harness(),
        &touch("elsewhere/unapproved"),
        &options,
    )
    .await;
    let compound = run(
        &approving_harness(&workspace, explicit.clone()),
        &format!("{}; true", touch("elsewhere/compound")),
        &options,
    )
    .await;

    // Assert
    assert_eq!(approved["exit_code"], 0, "{approved}");
    assert!(approved.get("sandbox").is_none(), "{approved}");
    assert!(outside.path("elsewhere/approved").exists());
    // A plain allow, no approval handler, or a command that is not plain
    // words keeps the command inside the sandbox.
    for (result, name) in [
        (&allowed, "elsewhere/allowed"),
        (&unapproved, "elsewhere/unapproved"),
    ] {
        assert_ne!(result["exit_code"], 0, "{result}");
        assert!(result["sandbox"].is_string(), "{result}");
        assert!(!outside.path(name).exists());
    }
    assert!(!outside.path("elsewhere/compound").exists(), "{compound}");
    let touch_path = std::fs::canonicalize("/usr/bin/touch")
        .expect("touch")
        .to_string_lossy()
        .into_owned();
    let command = |name: &str| {
        Some(vec![
            touch_path.clone(),
            outside.path(name).display().to_string(),
        ])
    };
    assert_eq!(
        *explicit.requests.lock().expect("approvals"),
        [
            (
                ToolEffects::ExecutesUnsandboxed,
                command("elsewhere/approved")
            ),
            (ToolEffects::Executes, None),
        ]
    );
    assert_eq!(
        *plain.requests.lock().expect("approvals"),
        [(
            ToolEffects::ExecutesUnsandboxed,
            command("elsewhere/allowed")
        )]
    );
}

#[tokio::test]
async fn native_excluded_commands_run_with_only_a_host_controlled_environment() {
    // Arrange
    let workspace = Workspace::new();
    let outside = Outside::new();
    std::fs::create_dir_all(outside.path("sessions/own")).expect("own session");
    let options = configuration(&workspace, |configuration| {
        configuration
            .with_temporary_directory(outside.path("sessions/own"))
            .expect("temporary directory")
            .with_environment("SANDBOX_ONLY".into(), "granted".into())
            .expect("sandbox value")
            .with_excluded_environment("EXCLUDED_ONLY".into(), "passed".into())
            .expect("excluded value")
            .with_excluded_command("/usr/bin/env".into())
            .expect("excluded command")
    });

    // Act
    let result = run(
        &approving_harness(&workspace, Approver::new(Decision::AllowUnsandboxed)),
        "env",
        &options,
    )
    .await;

    // Assert
    let stdout = result["stdout"].as_str().expect("stdout");
    assert!(stdout.contains("EXCLUDED_ONLY=passed\n"), "{result}");
    assert!(stdout.contains("PATH=/usr/bin:/bin\n"), "{result}");
    assert!(!stdout.contains("SANDBOX_ONLY"), "{result}");
    assert!(!stdout.contains("TMPDIR"), "{result}");
}

#[tokio::test]
async fn native_full_disk_read_hides_other_sessions_beside_the_temporary_directory() {
    // Arrange
    let workspace = Workspace::new();
    let outside = Outside::new();
    std::fs::create_dir_all(outside.path("sessions/own")).expect("own session");
    std::fs::create_dir_all(outside.path("sessions/other")).expect("other session");
    std::fs::write(outside.path("sessions/other/secret"), "secret-value").expect("secret");
    let options = configuration(&workspace, |configuration| {
        configuration
            .with_temporary_directory(outside.path("sessions/own"))
            .expect("temporary directory")
    });

    // Act
    let result = run(
        &workspace.harness(),
        &format!(
            "printf mine > \"$TMPDIR/file\" && cat \"$TMPDIR/file\"; echo; cat {}; echo \
             \"other=$?\"",
            quoted(&outside.path("sessions/other/secret"))
        ),
        &options,
    )
    .await;

    // Assert
    let stdout = result["stdout"].as_str().expect("stdout");
    assert!(stdout.starts_with("mine\n"), "{result}");
    assert!(stdout.contains("other=1"), "{result}");
    assert!(!stdout.contains("secret-value"), "{result}");
}

/// Starts a listener at `path` that greets its one connection.
fn greeting_socket(path: &Path) {
    let listener = std::os::unix::net::UnixListener::bind(path).expect("socket");
    std::thread::spawn(move || {
        if let Some(Ok(mut stream)) = listener.incoming().next() {
            let _ = std::io::Write::write_all(&mut stream, b"hello");
        }
    });
}

/// Seatbelt allows Unix-domain sockets by path.
#[cfg(target_os = "macos")]
#[tokio::test]
async fn native_unix_socket_allowlist_allows_only_listed_sockets() {
    // Arrange
    let workspace = Workspace::new();
    // Socket paths are limited to about 100 bytes, so keep them short.
    let sockets = tempfile::tempdir_in("/tmp").expect("socket directory");
    let sockets = sockets.path().canonicalize().expect("canonical sockets");
    for name in ["listed", "unlisted"] {
        greeting_socket(&sockets.join(name));
    }
    std::os::unix::fs::symlink(sockets.join("listed"), sockets.join("alias"))
        .expect("socket alias");
    let options = configuration(&workspace, |configuration| {
        configuration
            .with_unix_socket(sockets.join("alias"))
            .expect("socket grant")
    });
    let harness = workspace.harness();
    // `-d` keeps `nc` from reading standard input, so it reads the greeting.
    let connect = |name: &str| format!("nc -d -U {}", quoted(&sockets.join(name)));

    // Act
    let listed = run(&harness, &connect("listed"), &options).await;
    let unlisted = run(&harness, &connect("unlisted"), &options).await;

    // Assert
    assert_eq!(listed["exit_code"], 0, "{listed}");
    assert_eq!(listed["stdout"], "hello");
    assert_ne!(unlisted["exit_code"], 0, "{unlisted}");
    assert_eq!(unlisted["stdout"], "", "{unlisted}");
}

/// Anonymous Unix-domain socket pairs, which async runtimes such as Tokio
/// create for signal handling, work on Linux with and without the network
/// grant, while opening a Unix-domain socket to connect to a path stays
/// refused.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn native_linux_allows_anonymous_socket_pairs_but_no_unix_socket() {
    // Arrange
    let workspace = Workspace::new();
    let sockets = tempfile::tempdir_in("/tmp").expect("socket directory");
    let socket = sockets
        .path()
        .canonicalize()
        .expect("canonical")
        .join("agent");
    greeting_socket(&socket);
    let command = format!(
        "perl -MSocket -e 'socketpair(my $a, my $b, AF_UNIX, SOCK_STREAM, PF_UNSPEC) or exit 3; \
         print \"pair\\n\"; socket(my $s, AF_UNIX, SOCK_STREAM, 0) or exit 0; connect($s, \
         pack_sockaddr_un($ARGV[0])) or exit 0; print \"connected\\n\"' {}",
        quoted(&socket)
    );
    let harness = workspace.harness();

    for options in [
        configuration(&workspace, std::convert::identity),
        configuration(&workspace, BashConfig::with_network),
    ] {
        // Act
        let result = run(&harness, &command, &options).await;

        // Assert
        assert_eq!(result["exit_code"], 0, "{result}");
        assert_eq!(result["stdout"], "pair\n", "{result}");
    }
}

/// Linux cannot allow sockets by path, so a socket grant warns, or, as
/// here, refuses the turn when the harness refuses to run without it.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn native_unix_socket_grants_are_refused_on_linux() {
    // Arrange
    let workspace = Workspace::new();
    let sockets = tempfile::tempdir_in("/tmp").expect("socket directory");
    let socket = sockets
        .path()
        .canonicalize()
        .expect("canonical")
        .join("agent");
    greeting_socket(&socket);
    let options = configuration(&workspace, |configuration| {
        configuration
            .with_unix_socket(socket.clone())
            .expect("socket grant")
    });

    // Act
    let result = workspace.harness().turn("true", options).await;

    // Assert
    assert!(
        matches!(
            result,
            Err(ag_harness::TurnError::SandboxUnavailable(
                ag_harness::sandbox::SandboxUnavailableReason::UnixSocketsUnsupported
            ))
        ),
        "{result:?}"
    );
}
