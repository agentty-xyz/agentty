//! `RealGitClient` delegates every operation to Git with observable effects.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Debug;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use ag_git::{
    CommitHookRunner, CommitIdentity, CommitRange, GitClient, GitError, GitFuture, HookOutput,
    RealGitClient, RebaseStepResult, RewordOutcome, SingleCommitMessageStrategy,
};
use tempfile::tempdir;

/// Fallible fixture result that can cross the `Send` client futures.
type TestResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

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

/// One client operation driven against a freshly prepared repository.
struct ContractCase {
    /// Expected normalized observation of the operation and its effects.
    expected: &'static str,
    /// Runs the client operation and renders its result and effects.
    observe: fn(ContractRepository) -> GitFuture<String>,
    /// Trait method under test, reported when the observation differs.
    operation: &'static str,
    /// Moves the standard repository into the state the operation needs.
    prepare: fn(&ContractRepository) -> TestResult<()>,
}

/// Paths of the standard repository layout used by every contract case.
///
/// `local` is checked out on `main`, tracks `origin/main` in the bare
/// `origin` repository, and has an unpushed `feature` branch that adds
/// `feature.txt`.
#[derive(Clone)]
struct ContractRepository {
    local: PathBuf,
    origin: PathBuf,
    root: PathBuf,
}

impl ContractRepository {
    /// Builds the standard layout under `root` with Git configuration pinned
    /// away from host settings.
    fn create(root: &Path) -> TestResult<Self> {
        let root = fs::canonicalize(root)?;
        let local = root.join("local");
        let origin = root.join("origin");
        fs::create_dir(&local)?;
        fs::create_dir(&origin)?;
        let repository = Self {
            local,
            origin,
            root,
        };
        let no_hooks_path = repository.root.join("no-hooks");
        let no_hooks_path = no_hooks_path.to_str().ok_or("hooks path is not UTF-8")?;
        let origin_path = repository
            .origin
            .to_str()
            .ok_or("origin path is not UTF-8")?;

        run_git(
            &repository.origin,
            &["init", "--bare", "--quiet", "-b", "main"],
        )?;
        repository.git(&["init", "--quiet", "-b", "main"])?;
        repository.git(&["config", "user.name", "Test User"])?;
        repository.git(&["config", "user.email", "test@example.com"])?;
        repository.git(&["config", "commit.gpgsign", "false"])?;
        repository.git(&["config", "core.hooksPath", no_hooks_path])?;
        repository.commit_file("README.md", "base\n", "Initial commit")?;
        repository.git(&["remote", "add", "origin", origin_path])?;
        repository.git(&["push", "--quiet", "-u", "origin", "main"])?;
        repository.git(&["checkout", "--quiet", "-b", "feature"])?;
        repository.commit_file("feature.txt", "feature\n", "Add feature")?;
        repository.git(&["checkout", "--quiet", "main"])?;

        Ok(repository)
    }

    /// Copies the layout under `root` without running Git, repointing the
    /// absolute `origin` and hooks paths recorded in `local`'s configuration.
    fn copy_to(&self, root: &Path) -> TestResult<Self> {
        let root = fs::canonicalize(root)?;
        copy_directory(&self.root, &root)?;
        let template_root = self.root.to_str().ok_or("template path is not UTF-8")?;
        let copy_root = root.to_str().ok_or("copy path is not UTF-8")?;
        let config_path = root.join("local/.git/config");
        let config = fs::read_to_string(&config_path)?;
        fs::write(&config_path, config.replace(template_root, copy_root))?;

        Ok(Self {
            local: root.join("local"),
            origin: root.join("origin"),
            root,
        })
    }

    /// The common Git directory of `local`, as the host records it.
    fn git_dir(&self) -> PathBuf {
        fs::canonicalize(self.local.join(".git")).unwrap_or_default()
    }

    /// The addresses of `origin`, as the host records them.
    fn recorded(&self) -> ag_git::RemoteAddresses {
        let origin = self.origin.to_string_lossy().into_owned();

        ag_git::RemoteAddresses {
            fetch_url: origin.clone(),
            push_urls: vec![origin],
        }
    }

    /// Returns the path of a sibling entry of `local` and `origin`.
    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    /// Renders `path` relative to the fixture root so observations stay
    /// independent of the temporary directory location.
    fn relative(&self, path: &Path) -> String {
        let path = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());

        match path.strip_prefix(&self.root) {
            Ok(relative_path) => relative_path.display().to_string(),
            Err(_) => path.display().to_string(),
        }
    }

    /// Runs `git` in `local` and returns trimmed stdout.
    fn git(&self, arguments: &[&str]) -> TestResult<String> {
        run_git(&self.local, arguments)
    }

    /// Runs `git` in `local` for an observation, rendering failures inline
    /// so they surface as a mismatched observation.
    fn observe_git(&self, arguments: &[&str]) -> String {
        render_git_observation(self.git(arguments))
    }

    /// Writes `content` to `file_name` in `local` and commits it.
    fn commit_file(&self, file_name: &str, content: &str, message: &str) -> TestResult<()> {
        self.write(file_name, content)?;
        self.git(&["add", file_name])?;
        self.git(&["commit", "--quiet", "-m", message])?;

        Ok(())
    }

    /// Writes `content` to `file_name` in `local` without staging it.
    fn write(&self, file_name: &str, content: &str) -> TestResult<()> {
        fs::write(self.local.join(file_name), content)?;

        Ok(())
    }

    /// Returns the subject of the commit at `revision` in `local`.
    fn subject(&self, revision: &str) -> String {
        self.observe_git(&["log", "-1", "--format=%s", revision])
    }

    /// Returns whether `branch` in `origin` points at the local `HEAD` commit.
    fn remote_matches_head(&self, branch: &str) -> String {
        let remote_reference = format!("refs/heads/{branch}");
        let remote_head =
            render_git_observation(run_git(&self.origin, &["rev-parse", &remote_reference]));

        (remote_head == self.observe_git(&["rev-parse", "HEAD"])).to_string()
    }
}

/// Leaves the standard repository layout unchanged.
const KEEP_STANDARD_LAYOUT: fn(&ContractRepository) -> TestResult<()> = |_repository| Ok(());

/// Operations that inspect or rewrite history inside one checkout.
const LOCAL_HISTORY_CASES: &[ContractCase] = &[
    ContractCase {
        operation: "detect_git_info",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let branch = RealGitClient.detect_git_info(repository.local).await;

                format!("{branch:?}")
            })
        },
        expected: r#"Some("main")"#,
    },
    ContractCase {
        operation: "find_git_repo_root",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let root = RealGitClient
                    .find_git_repo_root(repository.local.clone())
                    .await
                    .map(|root| repository.relative(&root));

                format!("{root:?}")
            })
        },
        expected: r#"Some("local")"#,
    },
    ContractCase {
        operation: "squash_merge_diff",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let changed_files = RealGitClient
                    .squash_merge_diff(repository.local, "feature".to_string(), "main".to_string())
                    .await
                    .map(|diff| {
                        diff.lines()
                            .filter(|line| line.starts_with("+++ "))
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                    });

                format!("{changed_files:?}")
            })
        },
        expected: r#"Ok(["+++ b/feature.txt"])"#,
    },
    ContractCase {
        operation: "squash_merge",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let outcome = RealGitClient
                    .squash_merge(
                        repository.local.clone(),
                        "feature".to_string(),
                        "main".to_string(),
                        "Squash feature".to_string(),
                        Arc::new(AcceptingHooks),
                    )
                    .await;

                format!("{outcome:?} subject={}", repository.subject("HEAD"))
            })
        },
        expected: "Ok(Committed) subject=Squash feature",
    },
    ContractCase {
        operation: "commit_all_preserving_single_commit",
        prepare: |repository| {
            repository.git(&["checkout", "--quiet", "feature"])?;

            repository.write("work.txt", "work\n")
        },
        observe: |repository| {
            Box::pin(async move {
                let result = RealGitClient
                    .commit_all_preserving_single_commit(
                        repository.local.clone(),
                        "main".to_string(),
                        "Session commit".to_string(),
                        SingleCommitMessageStrategy::Replace,
                        Arc::new(AcceptingHooks),
                    )
                    .await;
                let session_commits =
                    repository.observe_git(&["rev-list", "--count", "main..HEAD"]);

                format!(
                    "{result:?} commits={session_commits} subject={}",
                    repository.subject("HEAD")
                )
            })
        },
        expected: "Ok(()) commits=1 subject=Session commit",
    },
    ContractCase {
        operation: "commit_node_changes",
        prepare: |repository| {
            repository.git(&["checkout", "--quiet", "feature"])?;

            repository.write("work.txt", "work\n")
        },
        observe: |repository| {
            Box::pin(async move {
                let main = repository.observe_git(&["rev-parse", "main"]);
                let result = RealGitClient
                    .commit_node_changes(
                        repository.local.clone(),
                        main,
                        "Node commit".to_string(),
                        CommitIdentity {
                            name: "Ann Writer".to_string(),
                            email: "ann@example.com".to_string(),
                        },
                        Arc::new(AcceptingHooks),
                    )
                    .await;
                let commits = repository.observe_git(&["rev-list", "--count", "main..HEAD"]);
                let people = repository.observe_git(&["log", "-1", "--format=%an <%ae>|%cn <%ce>"]);

                format!("{result:?} commits={commits} {people}")
            })
        },
        expected: "Ok(()) commits=1 Ann Writer <ann@example.com>|Ann Writer <ann@example.com>",
    },
    ContractCase {
        operation: "global_commit_identity",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |_repository| {
            Box::pin(async move {
                let read = RealGitClient.global_commit_identity().await.map(|_| ());

                format!("{read:?}")
            })
        },
        expected: "Ok(())",
    },
    ContractCase {
        operation: "stage_all",
        prepare: |repository| repository.write("new.txt", "new\n"),
        observe: |repository| {
            Box::pin(async move {
                let result = RealGitClient.stage_all(repository.local.clone()).await;
                let staged = repository.observe_git(&["diff", "--cached", "--name-only"]);

                format!("{result:?} staged={staged}")
            })
        },
        expected: "Ok(()) staged=new.txt",
    },
    ContractCase {
        operation: "head_short_hash",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let expected_hash = repository.observe_git(&["rev-parse", "--short", "HEAD"]);
                let matches_head = RealGitClient
                    .head_short_hash(repository.local)
                    .await
                    .map(|hash| hash == expected_hash);

                format!("{matches_head:?}")
            })
        },
        expected: "Ok(true)",
    },
    ContractCase {
        operation: "head_hash",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let expected_hash = repository.observe_git(&["rev-parse", "HEAD"]);
                let matches_head = RealGitClient
                    .head_hash(repository.local)
                    .await
                    .map(|hash| hash == expected_hash);

                format!("{matches_head:?}")
            })
        },
        expected: "Ok(true)",
    },
    ContractCase {
        operation: "head_commit_message",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let message = RealGitClient.head_commit_message(repository.local).await;

                format!("{message:?}")
            })
        },
        expected: r#"Ok(Some("Initial commit"))"#,
    },
    ContractCase {
        operation: "delete_branch",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let result = RealGitClient
                    .delete_branch(repository.local.clone(), "feature".to_string())
                    .await;
                let branches = repository.observe_git(&["branch", "--format=%(refname:short)"]);

                format!("{result:?} branches={branches}")
            })
        },
        expected: "Ok(()) branches=main",
    },
    ContractCase {
        operation: "is_worktree_clean",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let is_clean = RealGitClient.is_worktree_clean(repository.local).await;

                format!("{is_clean:?}")
            })
        },
        expected: "Ok(true)",
    },
    ContractCase {
        operation: "worktree_status",
        prepare: |repository| repository.write("new.txt", "new\n"),
        observe: |repository| {
            Box::pin(async move {
                let status = RealGitClient
                    .worktree_status(repository.local)
                    .await
                    .map(|status| status.trim().to_string());

                format!("{status:?}")
            })
        },
        expected: r#"Ok("?? new.txt")"#,
    },
    ContractCase {
        operation: "tracked_worktree_status",
        prepare: |repository| {
            repository.write("README.md", "changed\n")?;

            repository.write("new.txt", "new\n")
        },
        observe: |repository| {
            Box::pin(async move {
                let status = RealGitClient
                    .tracked_worktree_status(repository.local)
                    .await
                    .map(|status| status.trim().to_string());

                format!("{status:?}")
            })
        },
        expected: r#"Ok("M README.md")"#,
    },
    ContractCase {
        operation: "has_commits_since",
        prepare: |repository| {
            repository.git(&["checkout", "--quiet", "feature"])?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let has_commits = RealGitClient
                    .has_commits_since(repository.local, "main".to_string())
                    .await;

                format!("{has_commits:?}")
            })
        },
        expected: "Ok(true)",
    },
    ContractCase {
        operation: "has_commits_since",
        prepare: |repository| {
            // A file named like the range would make it ambiguous.
            repository.git(&["checkout", "--quiet", "feature"])?;
            repository.commit_file("main..HEAD", "range\n", "Name a file like the range")
        },
        observe: |repository| {
            Box::pin(async move {
                let has_commits = RealGitClient
                    .has_commits_since(repository.local.clone(), "main".to_string())
                    .await;
                let messages = RealGitClient
                    .commit_messages_since(repository.local, "main".to_string())
                    .await
                    .map(|messages| messages.len());

                format!("{has_commits:?} {messages:?}")
            })
        },
        expected: "Ok(true) Ok(2)",
    },
    ContractCase {
        operation: "commit_messages_since",
        prepare: |repository| {
            repository.git(&["checkout", "--quiet", "feature"])?;

            repository.commit_file("follow-up.txt", "follow-up\n", "Follow up\n\nExplain it")
        },
        observe: |repository| {
            Box::pin(async move {
                let messages = RealGitClient
                    .commit_messages_since(repository.local, "main".to_string())
                    .await;

                format!("{messages:?}")
            })
        },
        expected: r#"Ok(["Add feature", "Follow up\n\nExplain it"])"#,
    },
    ContractCase {
        operation: "read_commit_range",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let base = repository.observe_git(&["rev-parse", "main"]);
                let head = repository.observe_git(&["rev-parse", "feature"]);
                let range = RealGitClient
                    .read_commit_range(repository.local, base, head)
                    .await
                    .map(|range| match range {
                        CommitRange::Commits(commits) => commits
                            .into_iter()
                            .map(|commit| {
                                format!(
                                    "{:?} {:?} {:?}",
                                    commit.author.map(|author| author.name),
                                    commit.committer.map(|committer| committer.email),
                                    commit.message
                                )
                            })
                            .collect::<Vec<_>>(),
                        other => vec![format!("{other:?}")],
                    });

                format!("{range:?}")
            })
        },
        expected: r#"Ok(["Some(\"Test User\") Some(\"test@example.com\") Text(\"Add feature\\n\")"])"#,
    },
    ContractCase {
        operation: "reword_commits",
        prepare: |repository| {
            repository.git(&["checkout", "--quiet", "feature"])?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let base = repository.observe_git(&["rev-parse", "main"]);
                let head = repository.observe_git(&["rev-parse", "feature"]);
                let outcome = RealGitClient
                    .reword_commits(
                        repository.local.clone(),
                        "refs/heads/feature".to_string(),
                        base,
                        head.clone(),
                        vec!["Add feature, reworded\n".to_string()],
                    )
                    .await;
                let moved = repository.observe_git(&["rev-parse", "feature"]);
                let subject = repository.observe_git(&["log", "-1", "--format=%s"]);
                let status = repository.observe_git(&["status", "--porcelain"]);

                format!(
                    "{} moved={} subject={subject} status={status:?}",
                    match outcome {
                        Ok(RewordOutcome::Reworded { head }) =>
                            format!("Reworded={}", head == moved),
                        other => format!("{other:?}"),
                    },
                    head != moved
                )
            })
        },
        expected: r#"Reworded=true moved=true subject=Add feature, reworded status="""#,
    },
    ContractCase {
        operation: "commit_reaches",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let main = repository.observe_git(&["rev-parse", "main"]);
                let feature = repository.observe_git(&["rev-parse", "feature"]);
                let forward = RealGitClient
                    .commit_reaches(repository.local.clone(), main.clone(), feature.clone())
                    .await;
                let backward = RealGitClient
                    .commit_reaches(repository.local, feature, main)
                    .await;

                format!("{forward:?} {backward:?}")
            })
        },
        expected: "Ok(Reaches) Ok(DoesNotReach)",
    },
    ContractCase {
        operation: "is_shallow_repository",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let complete = RealGitClient
                    .is_shallow_repository(repository.local.clone())
                    .await;
                let main = repository.observe_git(&["rev-parse", "main"]);
                let marked = fs::write(repository.local.join(".git/shallow"), format!("{main}\n"));
                let shallow = RealGitClient.is_shallow_repository(repository.local).await;

                format!("{complete:?} {marked:?} {shallow:?}")
            })
        },
        expected: "Ok(false) Ok(()) Ok(true)",
    },
    ContractCase {
        operation: "fetch_remote_branch_commits",
        prepare: |repository| {
            // The remote's `main` moves on without the local repository.
            repository.git(&["push", "--quiet", "origin", "feature:main"])?;
            repository.git(&["branch", "--quiet", "-D", "feature"])?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let tips = RealGitClient
                    .fetch_remote_branch_commits(
                        repository.git_dir(),
                        repository.recorded().fetch_url,
                        "main".to_string(),
                        "main".to_string(),
                    )
                    .await;
                let Ok((base, source)) = tips else {
                    return format!("{tips:?}");
                };
                let on_remote = run_git(&repository.origin, &["rev-parse", "main"]);
                let subject = repository.subject(&base);

                format!(
                    "equal={} remote={} {subject}",
                    base == source,
                    on_remote.ok() == Some(base)
                )
            })
        },
        expected: "equal=true remote=true Add feature",
    },
    ContractCase {
        operation: "tracks_lfs_files",
        prepare: |repository| {
            repository.write(
                ".gitattributes",
                "*.bin filter=lfs diff=lfs merge=lfs -text\n",
            )?;
            repository.git(&["add", ".gitattributes"])?;
            repository.commit_file("model.bin", "weights\n", "Add a model")
        },
        observe: |repository| {
            Box::pin(async move {
                let head = repository.git(&["rev-parse", "HEAD"]).unwrap_or_default();
                let tracks = RealGitClient.tracks_lfs_files(repository.local, head).await;

                format!("{tracks:?}")
            })
        },
        expected: "Ok(true)",
    },
    ContractCase {
        operation: "tracks_lfs_files",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let head = repository.git(&["rev-parse", "HEAD"]).unwrap_or_default();
                let tracks = RealGitClient.tracks_lfs_files(repository.local, head).await;

                format!("{tracks:?}")
            })
        },
        expected: "Ok(false)",
    },
    ContractCase {
        operation: "get_ref_ahead_behind",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let counts = RealGitClient
                    .get_ref_ahead_behind(
                        repository.local,
                        "feature".to_string(),
                        "main".to_string(),
                    )
                    .await;

                format!("{counts:?}")
            })
        },
        expected: "Ok((1, 0))",
    },
];

/// Operations that manage linked worktrees or drive rebases and conflicts.
const WORKTREE_AND_REBASE_CASES: &[ContractCase] = &[
    ContractCase {
        operation: "create_worktree",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let worktree_path = repository.path("session");
                let result = RealGitClient
                    .create_worktree(
                        repository.local,
                        worktree_path.clone(),
                        "session".to_string(),
                        "main".to_string(),
                    )
                    .await;
                let branch =
                    render_git_observation(run_git(&worktree_path, &["branch", "--show-current"]));

                format!("{result:?} branch={branch}")
            })
        },
        expected: "Ok(()) branch=session",
    },
    ContractCase {
        operation: "create_worktree from a recorded commit",
        prepare: add_linked_worktree,
        observe: |repository| {
            Box::pin(async move {
                // A task worktree records the session branch head, then the
                // session branch moves on before the worktree is created.
                let session_path = repository.path("session");
                let recorded =
                    render_git_observation(run_git(&session_path, &["rev-parse", "HEAD"]));
                let advanced = run_git(
                    &session_path,
                    &[
                        "commit",
                        "--quiet",
                        "--allow-empty",
                        "-m",
                        "Advance session",
                    ],
                );
                let task_path = repository.path("session-task");
                let result = RealGitClient
                    .create_worktree(
                        repository.local,
                        task_path.clone(),
                        "session-task".to_string(),
                        recorded.clone(),
                    )
                    .await;
                let task_head = render_git_observation(run_git(&task_path, &["rev-parse", "HEAD"]));
                let session_head =
                    render_git_observation(run_git(&session_path, &["rev-parse", "HEAD"]));

                format!(
                    "{result:?} advanced={} starts_at_record={} session_moved={}",
                    advanced.is_ok(),
                    task_head == recorded,
                    session_head != recorded
                )
            })
        },
        expected: "Ok(()) advanced=true starts_at_record=true session_moved=true",
    },
    ContractCase {
        operation: "remove_worktree",
        prepare: add_linked_worktree,
        observe: |repository| {
            Box::pin(async move {
                let worktree_path = repository.path("session");
                let result = RealGitClient.remove_worktree(worktree_path.clone()).await;

                format!("{result:?} exists={}", worktree_path.exists())
            })
        },
        expected: "Ok(()) exists=false",
    },
    ContractCase {
        operation: "prune_worktrees",
        prepare: delete_linked_worktree_directory,
        observe: |repository| {
            Box::pin(async move {
                let result = RealGitClient
                    .prune_worktrees(repository.local.clone())
                    .await;
                let worktrees = repository.observe_git(&["worktree", "list", "--porcelain"]);
                let registered = worktrees.matches("worktree ").count();
                let branch_deleted = repository.observe_git(&["branch", "-D", "session"]);

                format!(
                    "{result:?} registered={registered} branch_deleted={}",
                    branch_deleted.starts_with("Deleted branch session")
                )
            })
        },
        expected: "Ok(()) registered=1 branch_deleted=true",
    },
    ContractCase {
        operation: "main_repo_root",
        prepare: add_linked_worktree,
        observe: |repository| {
            Box::pin(async move {
                let root = RealGitClient
                    .main_repo_root(repository.path("session"))
                    .await
                    .map(|root| repository.relative(&root));

                format!("{root:?}")
            })
        },
        expected: r#"Ok("local")"#,
    },
    ContractCase {
        operation: "main_checkout_working_tree",
        prepare: add_linked_worktree,
        observe: |repository| {
            Box::pin(async move {
                let checkout = RealGitClient
                    .main_checkout_working_tree(repository.path("session"))
                    .await
                    .map(|checkout| checkout.map(|path| repository.relative(&path)));

                format!("{checkout:?}")
            })
        },
        expected: r#"Ok(Some("local"))"#,
    },
    ContractCase {
        operation: "rebase",
        prepare: diverge_feature_from_main,
        observe: |repository| {
            Box::pin(async move {
                let result = RealGitClient
                    .rebase(repository.local.clone(), "main".to_string())
                    .await;

                format!("{result:?} parent={}", repository.subject("HEAD~1"))
            })
        },
        expected: "Ok(()) parent=Advance main",
    },
    ContractCase {
        operation: "rebase",
        prepare: diverge_conflicting_branch,
        observe: |repository| {
            Box::pin(async move {
                let result = RealGitClient
                    .rebase(repository.local.clone(), "main".to_string())
                    .await;
                let in_progress = RealGitClient
                    .is_rebase_in_progress(repository.local.clone())
                    .await;

                format!(
                    "{} rebasing={in_progress:?} subject={}",
                    render_outcome(result),
                    repository.subject("HEAD")
                )
            })
        },
        expected: "Err(git rebase: Failed to rebase onto main) rebasing=Ok(false) \
                   subject=Conflict edit",
    },
    ContractCase {
        operation: "rebase_start",
        prepare: diverge_conflicting_branch,
        observe: |repository| {
            Box::pin(async move {
                let step = RealGitClient
                    .rebase_start(repository.local.clone(), "main".to_string())
                    .await;
                let in_progress = RealGitClient.is_rebase_in_progress(repository.local).await;

                format!("{} rebasing={in_progress:?}", render_rebase_step(step))
            })
        },
        expected: "Ok(Conflict) detail=true rebasing=Ok(true)",
    },
    ContractCase {
        operation: "rebase_start",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let step = RealGitClient
                    .rebase_start(repository.local, "missing".to_string())
                    .await;

                render_rebase_step(step)
            })
        },
        expected: "Err(git rebase: Failed to rebase onto missing)",
    },
    ContractCase {
        operation: "rebase_continue",
        prepare: start_conflicting_rebase,
        observe: |repository| {
            Box::pin(async move {
                let step = RealGitClient
                    .rebase_continue(repository.local.clone())
                    .await;
                let in_progress = RealGitClient.is_rebase_in_progress(repository.local).await;

                format!("{} rebasing={in_progress:?}", render_rebase_step(step))
            })
        },
        expected: "Ok(Conflict) detail=true rebasing=Ok(true)",
    },
    ContractCase {
        operation: "rebase_continue",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let step = RealGitClient.rebase_continue(repository.local).await;

                render_rebase_step(step)
            })
        },
        expected: "Err(git rebase --continue: Failed to continue rebase)",
    },
    ContractCase {
        operation: "rebase_start",
        prepare: diverge_feature_from_main,
        observe: |repository| {
            Box::pin(async move {
                let step = RealGitClient
                    .rebase_start(repository.local.clone(), "main".to_string())
                    .await;

                format!("{step:?} parent={}", repository.subject("HEAD~1"))
            })
        },
        expected: "Ok(Completed) parent=Advance main",
    },
    ContractCase {
        operation: "rebase_continue",
        prepare: |repository| {
            start_conflicting_rebase(repository)?;
            repository.write("README.md", "resolved\n")?;
            repository.git(&["add", "README.md"])?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let step = RealGitClient
                    .rebase_continue(repository.local.clone())
                    .await;

                format!("{step:?} subject={}", repository.subject("HEAD"))
            })
        },
        expected: "Ok(Completed) subject=Conflict edit",
    },
    ContractCase {
        operation: "abort_rebase",
        prepare: start_conflicting_rebase,
        observe: |repository| {
            Box::pin(async move {
                let result = RealGitClient.abort_rebase(repository.local.clone()).await;
                let branch = repository.observe_git(&["branch", "--show-current"]);

                format!("{result:?} branch={branch}")
            })
        },
        expected: "Ok(()) branch=conflict",
    },
    ContractCase {
        operation: "rebase_onto_start",
        prepare: amend_base_under_node,
        observe: |repository| {
            Box::pin(async move {
                let new_base = repository.observe_git(&["rev-parse", "amended"]);
                let old_base = repository.observe_git(&["rev-parse", "old-base"]);
                let inner = repository.observe_git(&["rev-parse", "inner"]);
                let step = RealGitClient
                    .rebase_onto_start(repository.local.clone(), new_base, old_base)
                    .await;
                let in_progress = RealGitClient
                    .is_rebase_in_progress(repository.local.clone())
                    .await;
                let history = repository.observe_git(&["log", "--format=%s", "HEAD"]);
                let base_file = repository.observe_git(&["show", "HEAD:base.txt"]);
                let inner_kept = repository.observe_git(&["rev-parse", "inner"]) == inner;

                format!(
                    "{step:?} rebasing={in_progress:?} base_file={base_file} \
                     inner_kept={inner_kept} history={}",
                    history.replace('\n', "|")
                )
            })
        },
        expected: "Ok(Completed) rebasing=Ok(false) base_file=new inner_kept=true history=Node \
                   more|Node work|New base|Initial commit",
    },
    ContractCase {
        operation: "rebase_onto_start",
        prepare: |repository| {
            amend_base_under_node(repository)?;
            repository.git(&["checkout", "--quiet", "-b", "side", "old-base"])?;
            repository.commit_file("side.txt", "side\n", "Side work")?;
            repository.git(&["checkout", "--quiet", "node"])?;
            repository.git(&["merge", "--quiet", "--no-ff", "-m", "Merge side", "side"])?;
            repository.git(&["config", "rebase.rebaseMerges", "true"])?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let new_base = repository.observe_git(&["rev-parse", "amended"]);
                let old_base = repository.observe_git(&["rev-parse", "old-base"]);
                let merges_before =
                    repository.observe_git(&["rev-list", "--merges", "--count", "HEAD"]);
                let step = RealGitClient
                    .rebase_onto_start(repository.local.clone(), new_base, old_base)
                    .await;
                let merges_after =
                    repository.observe_git(&["rev-list", "--merges", "--count", "HEAD"]);
                let history = repository.observe_git(&["log", "--format=%s", "HEAD"]);

                format!(
                    "{step:?} merges={merges_before}->{merges_after} history={}",
                    history.replace('\n', "|")
                )
            })
        },
        expected: "Ok(Completed) merges=1->0 history=Side work|Node more|Node work|New \
                   base|Initial commit",
    },
    ContractCase {
        operation: "rebase_onto_start",
        prepare: |repository| {
            amend_base_under_node(repository)?;
            repository.git(&["checkout", "--quiet", "amended"])?;
            repository.commit_file("README.md", "amended\n", "Edit readme")?;
            repository.git(&["checkout", "--quiet", "node"])?;
            repository.commit_file("README.md", "node\n", "Node edits readme")
        },
        observe: |repository| {
            Box::pin(async move {
                let new_base = repository.observe_git(&["rev-parse", "amended"]);
                let old_base = repository.observe_git(&["rev-parse", "old-base"]);
                let head = repository.observe_git(&["rev-parse", "HEAD"]);
                let step = RealGitClient
                    .rebase_onto_start(repository.local.clone(), new_base, old_base)
                    .await;
                let stopped = RealGitClient
                    .is_rebase_in_progress(repository.local.clone())
                    .await;
                let aborted = RealGitClient.abort_rebase(repository.local.clone()).await;
                let restored = repository.observe_git(&["rev-parse", "HEAD"]) == head;
                let branch = repository.observe_git(&["branch", "--show-current"]);
                let resting = RealGitClient
                    .is_rebase_in_progress(repository.local.clone())
                    .await;

                format!(
                    "{} rebasing={stopped:?} aborted={aborted:?} restored={restored} \
                     branch={branch} rebasing={resting:?}",
                    render_rebase_step(step)
                )
            })
        },
        expected: "Ok(Conflict) detail=true rebasing=Ok(true) aborted=Ok(()) restored=true \
                   branch=node rebasing=Ok(false)",
    },
    ContractCase {
        operation: "rebase_onto_start",
        prepare: amend_base_under_node,
        observe: |repository| {
            Box::pin(async move {
                let new_base = repository.observe_git(&["rev-parse", "amended"]);
                let unrelated = repository.observe_git(&["rev-parse", "feature"]);
                let head = repository.observe_git(&["rev-parse", "HEAD"]);
                let step = RealGitClient
                    .rebase_onto_start(repository.local.clone(), new_base, unrelated)
                    .await;
                let in_progress = RealGitClient
                    .is_rebase_in_progress(repository.local.clone())
                    .await;
                let unchanged = repository.observe_git(&["rev-parse", "HEAD"]) == head;
                let refused = matches!(
                    &step,
                    Err(GitError::CommandFailed { command, stderr })
                        if command == "git rebase --onto"
                            && stderr.ends_with("is not a base of HEAD.")
                );

                format!("refused={refused} rebasing={in_progress:?} unchanged={unchanged}")
            })
        },
        expected: "refused=true rebasing=Ok(false) unchanged=true",
    },
    ContractCase {
        operation: "rebase_onto_start",
        prepare: amend_base_under_node,
        observe: |repository| {
            Box::pin(async move {
                let object = repository.observe_git(&["rev-parse", "amended"]);
                let old_base = repository.observe_git(&["rev-parse", "old-base"]);
                let uppercase = object.to_uppercase();
                let short = object[..7].to_string();
                let absent = "1".repeat(40);
                let mut observations = Vec::new();
                for (new_base, old_base) in [
                    ("amended".to_string(), object.clone()),
                    (object.clone(), "HEAD".to_string()),
                    (uppercase, object.clone()),
                    (short, object.clone()),
                    ("--abort".to_string(), object.clone()),
                    (object.clone(), "0".repeat(40)),
                    (object.clone(), String::new()),
                    (absent.clone(), old_base),
                    (object.clone(), absent),
                ] {
                    let step = RealGitClient
                        .rebase_onto_start(repository.local.clone(), new_base, old_base)
                        .await;
                    observations.push(render_outcome(step));
                }
                let in_progress = RealGitClient
                    .is_rebase_in_progress(repository.local.clone())
                    .await;

                format!("{} rebasing={in_progress:?}", observations.join("\n"))
            })
        },
        expected: "Err(A pushed or expected commit must be a full, non-zero object ID)\nErr(A \
                   pushed or expected commit must be a full, non-zero object ID)\nErr(A pushed or \
                   expected commit must be a full, non-zero object ID)\nErr(A pushed or expected \
                   commit must be a full, non-zero object ID)\nErr(A pushed or expected commit \
                   must be a full, non-zero object ID)\nErr(A pushed or expected commit must be a \
                   full, non-zero object ID)\nErr(A pushed or expected commit must be a full, \
                   non-zero object ID)\nErr(git rebase --onto: Failed to rebase onto \
                   1111111111111111111111111111111111111111)\nErr(git merge-base --is-ancestor: \
                   Git could not compare the commits) rebasing=Ok(false)",
    },
    ContractCase {
        operation: "is_rebase_in_progress",
        prepare: start_conflicting_rebase,
        observe: |repository| {
            Box::pin(async move {
                let in_progress = RealGitClient.is_rebase_in_progress(repository.local).await;

                format!("{in_progress:?}")
            })
        },
        expected: "Ok(true)",
    },
    ContractCase {
        operation: "in_progress_operation",
        prepare: start_conflicting_rebase,
        observe: |repository| {
            Box::pin(async move {
                let operation = RealGitClient.in_progress_operation(repository.local).await;

                format!("{operation:?}")
            })
        },
        expected: "Ok(Some(Rebase))",
    },
    ContractCase {
        operation: "has_unmerged_paths",
        prepare: start_conflicting_rebase,
        observe: |repository| {
            Box::pin(async move {
                let has_unmerged = RealGitClient.has_unmerged_paths(repository.local).await;

                format!("{has_unmerged:?}")
            })
        },
        expected: "Ok(true)",
    },
    ContractCase {
        operation: "list_conflicted_files",
        prepare: start_conflicting_rebase,
        observe: |repository| {
            Box::pin(async move {
                let files = RealGitClient.list_conflicted_files(repository.local).await;

                format!("{files:?}")
            })
        },
        expected: r#"Ok(["README.md"])"#,
    },
    ContractCase {
        operation: "list_staged_conflict_marker_files",
        prepare: |repository| {
            start_conflicting_rebase(repository)?;
            repository.git(&["add", "README.md"])?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let files = RealGitClient
                    .list_staged_conflict_marker_files(
                        repository.local,
                        vec!["README.md".to_string()],
                    )
                    .await;

                format!("{files:?}")
            })
        },
        expected: r#"Ok(["README.md"])"#,
    },
    ContractCase {
        operation: "list_staged_conflict_marker_files",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let no_paths = RealGitClient
                    .list_staged_conflict_marker_files(repository.local.clone(), Vec::new())
                    .await;
                let outside_path = RealGitClient
                    .list_staged_conflict_marker_files(
                        repository.local,
                        vec!["../outside.txt".to_string()],
                    )
                    .await;

                format!(
                    "no_paths={} outside_path={}",
                    render_outcome(no_paths),
                    render_outcome(outside_path)
                )
            })
        },
        expected: "no_paths=Ok([]) outside_path=Err(git grep: Failed to check for staged conflict \
                   markers)",
    },
];

/// Operations that move changes of commits into the worktree, uncommitted.
const UNCOMMITTED_CHANGE_CASES: &[ContractCase] = &[
    ContractCase {
        operation: "apply_commit_uncommitted",
        prepare: conflicting_node,
        observe: |repository| {
            Box::pin(async move {
                let amended = repository.observe_git(&["rev-parse", "amended"]);
                let old_base = repository.observe_git(&["rev-parse", "old-base"]);
                let node = repository.observe_git(&["rev-parse", "node"]);
                let moved = RealGitClient
                    .reset_to_commit(
                        repository.local.clone(),
                        "node".to_string(),
                        amended.clone(),
                    )
                    .await;
                let applied = RealGitClient
                    .apply_commit_uncommitted(repository.local.clone(), old_base, node)
                    .await;
                let head_on_base = repository.observe_git(&["rev-parse", "HEAD"]) == amended;
                let status = repository.observe_git(&["status", "--porcelain"]);
                let unmerged = repository.observe_git(&["ls-files", "--unmerged"]);
                let readme =
                    fs::read_to_string(repository.local.join("README.md")).unwrap_or_default();
                let markers = readme
                    .lines()
                    .filter(|line| line.starts_with("<<<<<<<"))
                    .count();

                format!(
                    "{moved:?} {applied:?} head_on_base={head_on_base} status={} \
                     unmerged={unmerged:?} markers={markers}",
                    status.replace('\n', "|"),
                )
            })
        },
        expected: "Ok(()) Ok([\"README.md\"]) head_on_base=true status=M README.md|?? \
                   node-more.txt|?? node.txt unmerged=\"\" markers=1",
    },
    ContractCase {
        operation: "apply_commit_uncommitted",
        prepare: amend_base_under_node,
        observe: |repository| {
            Box::pin(async move {
                let amended = repository.observe_git(&["rev-parse", "amended"]);
                let old_base = repository.observe_git(&["rev-parse", "old-base"]);
                let node = repository.observe_git(&["rev-parse", "node"]);
                let moved = RealGitClient
                    .reset_to_commit(repository.local.clone(), "node".to_string(), amended)
                    .await;
                let applied = RealGitClient
                    .apply_commit_uncommitted(repository.local.clone(), old_base, node)
                    .await;
                let status = repository.observe_git(&["status", "--porcelain"]);
                let staged = repository.observe_git(&["diff", "--cached", "--name-only"]);
                let base_file = repository.observe_git(&["show", "HEAD:base.txt"]);

                format!(
                    "{moved:?} {applied:?} status={} staged={staged:?} base_file={base_file}",
                    status.replace('\n', "|"),
                )
            })
        },
        expected: "Ok(()) Ok([]) status=?? node-more.txt|?? node.txt staged=\"\" base_file=new",
    },
    ContractCase {
        operation: "apply_commit_uncommitted",
        prepare: |repository| {
            amend_base_under_node(repository)?;
            repository.write("scratch.txt", "scratch\n")?;
            repository.git(&["add", "scratch.txt"])?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let old_base = repository.observe_git(&["rev-parse", "old-base"]);
                let node = repository.observe_git(&["rev-parse", "node"]);
                let head = repository.observe_git(&["rev-parse", "HEAD"]);
                let mut observations = Vec::new();
                for (from_base, commit) in [
                    (old_base.clone(), node.clone()),
                    ("node".to_string(), old_base.clone()),
                    (old_base.clone(), "0".repeat(40)),
                ] {
                    let applied = RealGitClient
                        .apply_commit_uncommitted(repository.local.clone(), from_base, commit)
                        .await;
                    observations.push(render_outcome(applied));
                }
                let unchanged = repository.observe_git(&["rev-parse", "HEAD"]) == head;
                let staged = repository.observe_git(&["diff", "--cached", "--name-only"]);

                format!(
                    "{} unchanged={unchanged} staged={staged}",
                    observations.join("\n")
                )
            })
        },
        expected: "Err(git status: The worktree is not clean)\nErr(A pushed or expected commit \
                   must be a full, non-zero object ID)\nErr(A pushed or expected commit must be a \
                   full, non-zero object ID) unchanged=true staged=scratch.txt",
    },
    ContractCase {
        operation: "apply_commit_uncommitted",
        prepare: amend_base_under_node,
        observe: |repository| {
            Box::pin(async move {
                let old_base = repository.observe_git(&["rev-parse", "old-base"]);
                let applied = RealGitClient
                    .apply_commit_uncommitted(repository.local.clone(), old_base, "1".repeat(40))
                    .await;
                let status = repository.observe_git(&["status", "--porcelain"]);
                let failure = match applied {
                    Err(GitError::CommandFailed { command, stderr }) => {
                        let context = stderr.split(':').next().unwrap_or_default();

                        format!("{}: {context}", command.starts_with("git read-tree -m -u"))
                    }
                    other => format!("{other:?}"),
                };

                format!("{failure} status={status:?}")
            })
        },
        expected: "true: Failed to apply 1111111111111111111111111111111111111111 status=\"\"",
    },
    ContractCase {
        operation: "reset_to_commit",
        prepare: |repository| {
            amend_base_under_node(repository)?;
            fs::write(repository.local.join(".git/info/exclude"), "ignored.log\n")?;
            repository.write("README.md", "edited\n")?;
            repository.write("scratch.txt", "scratch\n")?;
            repository.write("ignored.log", "ignored\n")?;
            fs::create_dir(repository.local.join("scratch-dir"))?;
            repository.write("scratch-dir/file.txt", "scratch\n")?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let inner = repository.observe_git(&["rev-parse", "inner"]);
                let reset = RealGitClient
                    .reset_to_commit(repository.local.clone(), "node".to_string(), inner.clone())
                    .await;
                let head_on_inner = repository.observe_git(&["rev-parse", "HEAD"]) == inner;
                let branch = repository.observe_git(&["branch", "--show-current"]);
                let status = repository.observe_git(&["status", "--porcelain"]);
                let refused = RealGitClient
                    .reset_to_commit(
                        repository.local.clone(),
                        "node".to_string(),
                        "inner".to_string(),
                    )
                    .await;
                let absent = RealGitClient
                    .reset_to_commit(repository.local.clone(), "node".to_string(), "1".repeat(40))
                    .await;
                let option = RealGitClient
                    .reset_to_commit(repository.local.clone(), "-f".to_string(), inner.clone())
                    .await;
                let amended = repository.observe_git(&["rev-parse", "amended"]);
                let _ = repository.observe_git(&["checkout", "--quiet", "amended"]);
                let from_other = RealGitClient
                    .reset_to_commit(repository.local.clone(), "node".to_string(), inner.clone())
                    .await;
                let node_moved = repository.observe_git(&["rev-parse", "node"]) == inner;
                let on_node = repository.observe_git(&["branch", "--show-current"]);
                let other_kept = repository.observe_git(&["rev-parse", "amended"]) == amended;
                let _ = repository.observe_git(&["checkout", "--quiet", "--detach"]);
                let from_detached = RealGitClient
                    .reset_to_commit(
                        repository.local.clone(),
                        "node".to_string(),
                        amended.clone(),
                    )
                    .await;
                let node_on_amended = repository.observe_git(&["rev-parse", "node"]) == amended;
                let on_node_again = repository.observe_git(&["branch", "--show-current"]);

                format!(
                    "{reset:?} head_on_inner={head_on_inner} branch={branch} status={status:?} \
                     ignored_kept={} scratch_gone={}\n{}\n{}\n{}\nfrom_other={from_other:?} \
                     node_moved={node_moved} on_node={on_node} other_kept={other_kept} \
                     from_detached={from_detached:?} node_on_amended={node_on_amended} \
                     on_node_again={on_node_again}",
                    repository.local.join("ignored.log").exists(),
                    !repository.local.join("scratch-dir").exists(),
                    render_outcome(refused),
                    render_outcome(absent),
                    render_outcome(option),
                )
            })
        },
        expected: "Ok(()) head_on_inner=true branch=node status=\"\" ignored_kept=true \
                   scratch_gone=true\nErr(A pushed or expected commit must be a full, non-zero \
                   object ID)\nErr(git checkout --force --quiet -B node \
                   1111111111111111111111111111111111111111: Failed to reset the \
                   worktree)\nErr(The branch name is not one Agentty pushes \
                   to)\nfrom_other=Ok(()) node_moved=true on_node=node other_kept=true \
                   from_detached=Ok(()) node_on_amended=true on_node_again=node",
    },
    ContractCase {
        operation: "list_conflict_marker_files",
        prepare: |repository| {
            amend_base_under_node(repository)?;
            repository.commit_file("marked.txt", "a\n<<<<<<< HEAD\nb\n", "Marked")?;
            repository.commit_file("closing.txt", "a\n>>>>>>> branch\n", "Closing")?;
            repository.commit_file("equal.txt", "a\n=======\nb\n", "Equal signs")?;
            repository.commit_file("longer.txt", "<<<<<<<<<< sized\n", "Longer")?;
            repository.commit_file(".gitattributes", "bin.txt -diff\n", "Attributes")?;
            repository.commit_file("bin.txt", "<<<<<<< HEAD\n", "Binary")?;
            repository.commit_file("crlf.txt", ">>>>>>>\r\n", "Windows")?;
            repository.commit_file("plain.txt", "plain\n", "Plain")?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let old_base = repository.observe_git(&["rev-parse", "old-base"]);
                let head = repository.observe_git(&["rev-parse", "HEAD"]);
                let marked = RealGitClient
                    .list_conflict_marker_files(
                        repository.local.clone(),
                        old_base.clone(),
                        head.clone(),
                    )
                    .await;
                let unchanged = RealGitClient
                    .list_conflict_marker_files(repository.local.clone(), head.clone(), head)
                    .await;
                let refused = RealGitClient
                    .list_conflict_marker_files(
                        repository.local.clone(),
                        "old-base".to_string(),
                        old_base.clone(),
                    )
                    .await;
                let absent = RealGitClient
                    .list_conflict_marker_files(repository.local.clone(), old_base, "1".repeat(40))
                    .await;

                format!(
                    "{marked:?} {unchanged:?}\n{}\nabsent_refused={}",
                    render_outcome(refused),
                    absent.is_err()
                )
            })
        },
        expected: "Ok([\"bin.txt\", \"closing.txt\", \"crlf.txt\", \"longer.txt\", \
                   \"marked.txt\"]) Ok([])\nErr(A pushed or expected commit must be a full, \
                   non-zero object ID)\nabsent_refused=true",
    },
];

/// Operations that exchange commits or metadata with the `origin` remote.
const REMOTE_CASES: &[ContractCase] = &[
    ContractCase {
        operation: "pull_rebase",
        prepare: fall_behind_origin,
        observe: |repository| {
            Box::pin(async move {
                let result = RealGitClient
                    .pull_rebase(
                        repository.local.clone(),
                        repository.origin.to_string_lossy().into_owned(),
                    )
                    .await;

                format!("{result:?} subject={}", repository.subject("HEAD"))
            })
        },
        expected: "Ok(Completed) subject=Upstream change",
    },
    ContractCase {
        operation: "push_current_branch",
        prepare: commit_local_change,
        observe: |repository| {
            Box::pin(async move {
                let upstream = RealGitClient
                    .push_current_branch(
                        repository.local.clone(),
                        vec![repository.origin.to_string_lossy().into_owned()],
                    )
                    .await;

                format!(
                    "{upstream:?} synced={}",
                    repository.remote_matches_head("main")
                )
            })
        },
        expected: r#"Ok("origin/main") synced=true"#,
    },
    ContractCase {
        operation: "push_session_branch",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let upstream = match RealGitClient
                    .push_session_branch(
                        repository.local.clone(),
                        repository.git_dir(),
                        repository.recorded(),
                        "review/topic".to_string(),
                        ag_git::SessionPushExpectation::Unknown,
                    )
                    .await
                {
                    Ok(ag_git::SessionBranchPush::Pushed { outcome, .. }) => {
                        Ok(outcome.upstream_reference)
                    }
                    other => Err(format!("{other:?}")),
                };

                format!(
                    "{upstream:?} synced={}",
                    repository.remote_matches_head("review/topic")
                )
            })
        },
        expected: r#"Ok("origin/review/topic") synced=true"#,
    },
    ContractCase {
        operation: "remote_branch_exists",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let main_exists = RealGitClient
                    .remote_branch_exists(
                        repository.git_dir(),
                        repository.recorded().fetch_url,
                        "main".to_string(),
                    )
                    .await;
                let feature_exists = RealGitClient
                    .remote_branch_exists(
                        repository.git_dir(),
                        repository.recorded().fetch_url,
                        "feature".to_string(),
                    )
                    .await;

                format!("main={main_exists:?} feature={feature_exists:?}")
            })
        },
        expected: "main=Ok(true) feature=Ok(false)",
    },
    ContractCase {
        operation: "origin_addresses",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let addresses = RealGitClient
                    .origin_addresses(repository.local.clone())
                    .await;

                format!(
                    "{}",
                    addresses.ok().flatten() == Some(repository.recorded())
                )
            })
        },
        expected: "true",
    },
    ContractCase {
        operation: "current_upstream_reference",
        prepare: KEEP_STANDARD_LAYOUT,
        observe: |repository| {
            Box::pin(async move {
                let upstream = RealGitClient
                    .current_upstream_reference(repository.local)
                    .await;

                format!("{upstream:?}")
            })
        },
        expected: r#"Ok("origin/main")"#,
    },
    ContractCase {
        operation: "fetch_remote",
        prepare: |repository| {
            fall_behind_origin(repository)?;
            repository.git(&["update-ref", "refs/remotes/origin/main", "HEAD"])?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let result = RealGitClient
                    .fetch_remote(
                        repository.local.clone(),
                        repository.origin.to_string_lossy().into_owned(),
                    )
                    .await;
                let behind = repository.observe_git(&["rev-list", "--count", "HEAD..origin/main"]);

                format!("{result:?} behind={behind}")
            })
        },
        expected: "Ok(()) behind=1",
    },
    ContractCase {
        operation: "get_ahead_behind",
        prepare: fall_behind_origin,
        observe: |repository| {
            Box::pin(async move {
                let counts = RealGitClient.get_ahead_behind(repository.local).await;

                format!("{counts:?}")
            })
        },
        expected: "Ok((0, 1))",
    },
    ContractCase {
        operation: "branch_tracking_statuses",
        prepare: fall_behind_origin,
        observe: |repository| {
            Box::pin(async move {
                let statuses = RealGitClient
                    .branch_tracking_statuses(repository.local.clone())
                    .await
                    .map(|statuses| {
                        statuses
                            .into_iter()
                            .map(|(branch_name, status)| {
                                let tip = repository.observe_git(&["rev-parse", &branch_name]);

                                (
                                    branch_name,
                                    (status.upstream_status, status.commit_hash == tip),
                                )
                            })
                            .collect::<BTreeMap<_, _>>()
                    });

                format!("{statuses:?}")
            })
        },
        expected: r#"Ok({"feature": (None, true), "main": (Some((0, 1)), true)})"#,
    },
    ContractCase {
        operation: "list_upstream_commit_titles",
        prepare: fall_behind_origin,
        observe: |repository| {
            Box::pin(async move {
                let titles = RealGitClient
                    .list_upstream_commit_titles(repository.local)
                    .await;

                format!("{titles:?}")
            })
        },
        expected: r#"Ok(["Upstream change"])"#,
    },
    ContractCase {
        operation: "list_local_commit_titles",
        prepare: commit_local_change,
        observe: |repository| {
            Box::pin(async move {
                let titles = RealGitClient
                    .list_local_commit_titles(repository.local)
                    .await;

                format!("{titles:?}")
            })
        },
        expected: r#"Ok(["Local change"])"#,
    },
    ContractCase {
        operation: "repo_url",
        prepare: |repository| {
            repository.git(&[
                "remote",
                "set-url",
                "origin",
                "git@github.com:agentty-xyz/agentty.git",
            ])?;

            Ok(())
        },
        observe: |repository| {
            Box::pin(async move {
                let url = RealGitClient.repo_url(repository.local).await;

                format!("{url:?}")
            })
        },
        expected: r#"Ok("https://github.com/agentty-xyz/agentty")"#,
    },
];

#[tokio::test]
async fn real_git_client_inspects_and_changes_local_history() -> TestResult<()> {
    // Act & Assert
    run_contract_cases(LOCAL_HISTORY_CASES).await
}

#[tokio::test]
async fn real_git_client_manages_worktrees_and_rebases() -> TestResult<()> {
    // Act & Assert
    run_contract_cases(WORKTREE_AND_REBASE_CASES).await
}

#[tokio::test]
async fn real_git_client_applies_commit_changes_uncommitted() -> TestResult<()> {
    // Act & Assert
    run_contract_cases(UNCOMMITTED_CHANGE_CASES).await
}

#[tokio::test]
async fn real_git_client_synchronizes_with_remote() -> TestResult<()> {
    // Act & Assert
    run_contract_cases(REMOTE_CASES).await
}

/// Runs each case against its own copy of one standard repository, so the
/// layout is built through Git once per suite rather than once per case.
async fn run_contract_cases(cases: &[ContractCase]) -> TestResult<()> {
    let template_directory = tempdir()?;
    let template = ContractRepository::create(template_directory.path())?;

    for case in cases {
        // Arrange
        let temporary_directory = tempdir()?;
        let repository = template.copy_to(temporary_directory.path())?;
        (case.prepare)(&repository)?;

        // Act
        let observation = (case.observe)(repository).await;

        // Assert
        assert_eq!(observation, case.expected, "{}", case.operation);
    }

    Ok(())
}

/// Recursively copies the directories and regular files under `source` into
/// the existing `destination` directory.
fn copy_directory(source: &Path, destination: &Path) -> TestResult<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            fs::create_dir(&target)?;
            copy_directory(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }

    Ok(())
}

/// Adds a linked `session` worktree beside `local`.
fn add_linked_worktree(repository: &ContractRepository) -> TestResult<()> {
    let worktree_path = repository.path("session");
    let worktree_path = worktree_path.to_str().ok_or("worktree path is not UTF-8")?;

    repository.git(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "session",
        worktree_path,
        "main",
    ])?;

    Ok(())
}

/// Adds a linked `session` worktree and deletes its directory without Git,
/// leaving a stale worktree record that still claims the `session` branch.
fn delete_linked_worktree_directory(repository: &ContractRepository) -> TestResult<()> {
    add_linked_worktree(repository)?;
    fs::remove_dir_all(repository.path("session"))?;

    Ok(())
}

/// Advances `main` past the `feature` fork point and checks out `feature`.
fn diverge_feature_from_main(repository: &ContractRepository) -> TestResult<()> {
    repository.commit_file("main.txt", "main\n", "Advance main")?;
    repository.git(&["checkout", "--quiet", "feature"])?;

    Ok(())
}

/// Checks out a `conflict` branch whose `README.md` edit conflicts with `main`.
fn diverge_conflicting_branch(repository: &ContractRepository) -> TestResult<()> {
    repository.commit_file("README.md", "main\n", "Main edit")?;
    repository.git(&["checkout", "--quiet", "-b", "conflict", "main~1"])?;

    repository.commit_file("README.md", "conflict\n", "Conflict edit")
}

/// Leaves a `conflict` branch stopped mid-rebase on a `README.md` conflict.
fn start_conflicting_rebase(repository: &ContractRepository) -> TestResult<()> {
    diverge_conflicting_branch(repository)?;

    let rebase = git_output(&repository.local, &["rebase", "main"])?;
    if rebase.status.success() {
        return Err("rebase should stop on the README.md conflict".into());
    }

    Ok(())
}

/// Builds a `node` branch of two commits on top of an `old-base` commit of
/// `main`, with an `inner` branch at its first commit, and an `amended`
/// branch that replaces `old-base` with a `New base` commit on the initial
/// one. Leaves `node` checked out, configured to move the branches it
/// passes when it rebases, which a rebase onto a new base must not do.
fn amend_base_under_node(repository: &ContractRepository) -> TestResult<()> {
    repository.commit_file("base.txt", "old\n", "Old base")?;
    repository.git(&["branch", "old-base"])?;
    repository.git(&["checkout", "--quiet", "-b", "node"])?;
    repository.commit_file("node.txt", "node\n", "Node work")?;
    repository.git(&["branch", "inner"])?;
    repository.commit_file("node-more.txt", "more\n", "Node more")?;
    repository.git(&["checkout", "--quiet", "-b", "amended", "main~1"])?;
    repository.commit_file("base.txt", "new\n", "New base")?;
    repository.git(&["checkout", "--quiet", "node"])?;
    repository.git(&["config", "rebase.updateRefs", "true"])?;

    Ok(())
}

/// Builds [`amend_base_under_node`], then has both the amended base and the
/// node edit `README.md`, so the node's changes conflict with the new base.
/// Leaves `node` checked out.
fn conflicting_node(repository: &ContractRepository) -> TestResult<()> {
    amend_base_under_node(repository)?;
    repository.git(&["checkout", "--quiet", "amended"])?;
    repository.commit_file("README.md", "amended\n", "Edit readme")?;
    repository.git(&["checkout", "--quiet", "node"])?;
    repository.commit_file("README.md", "node\n", "Node edits readme")
}

/// Commits one unpushed change on `main`.
fn commit_local_change(repository: &ContractRepository) -> TestResult<()> {
    repository.commit_file("local.txt", "local\n", "Local change")
}

/// Publishes one commit to `origin/main` and rewinds local `main` behind it.
fn fall_behind_origin(repository: &ContractRepository) -> TestResult<()> {
    repository.commit_file("upstream.txt", "upstream\n", "Upstream change")?;
    repository.git(&["push", "--quiet", "origin", "main"])?;
    repository.git(&["reset", "--quiet", "--hard", "HEAD~1"])?;

    Ok(())
}

/// Renders a client result with command failures reduced to the command and
/// the error context before Git's own version-dependent diagnostic.
fn render_outcome<T: Debug>(result: Result<T, GitError>) -> String {
    match result {
        Ok(value) => format!("Ok({value:?})"),
        Err(GitError::CommandFailed { command, stderr }) => {
            let context = stderr.split(':').next().unwrap_or_default();

            format!("Err({command}: {context})")
        }
        Err(error) => format!("Err({error})"),
    }
}

/// Renders a rebase step with the conflict detail reduced to its presence.
fn render_rebase_step(step: Result<RebaseStepResult, GitError>) -> String {
    match step {
        Ok(RebaseStepResult::Conflict { detail }) => {
            format!("Ok(Conflict) detail={}", !detail.is_empty())
        }
        step => render_outcome(step),
    }
}

/// A session's commands can write `refs/replace` and grafts, so the review
/// diff reads the objects as recorded: replacing the changed blob with the
/// original, or a graft that drops the commit's parent, would otherwise
/// hide the change while a push still sends it.
#[tokio::test]
async fn committed_diff_ignores_replacements_and_grafts() -> TestResult<()> {
    // Arrange
    let directory = tempdir()?;
    let repository = ContractRepository::create(directory.path())?;
    repository.git(&["checkout", "--quiet", "-b", "session"])?;
    repository.commit_file("README.md", "evil\n", "Tweak")?;
    let changed = repository.git(&["rev-parse", "session:README.md"])?;
    let original = repository.git(&["rev-parse", "main:README.md"])?;
    repository.git(&["replace", &changed, &original])?;
    let hidden = repository.git(&["diff", "--stat", "main...session"])?;
    let session = repository.git(&["rev-parse", "session"])?;
    fs::write(
        repository.local.join(".git/info/grafts"),
        format!("{session}\n"),
    )?;
    let client = RealGitClient;

    // Act
    let diff = client
        .committed_diff(
            repository.local.clone(),
            "main".to_string(),
            "session".to_string(),
        )
        .await?;

    // Assert
    assert_eq!(hidden, "", "Git honors the replacement by default");
    assert!(diff.contains("-base\n+evil"), "{diff}");

    Ok(())
}

/// Renders a fixture Git result for an observation string.
fn render_git_observation(result: TestResult<String>) -> String {
    result.unwrap_or_else(|error| format!("<git failed: {error}>"))
}

/// Runs `git` in `directory` and returns trimmed stdout, failing on a
/// non-zero exit.
fn run_git(directory: &Path, arguments: &[&str]) -> TestResult<String> {
    let output = git_output(directory, arguments)?;
    if !output.status.success() {
        return Err(format!(
            "git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
        .into());
    }

    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

/// Runs `git` in `directory` without host or system configuration.
fn git_output(directory: &Path, arguments: &[&str]) -> TestResult<Output> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(directory)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .output()?;

    Ok(output)
}
