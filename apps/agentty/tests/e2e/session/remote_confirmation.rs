//! Confirming where a project publishes before a session pushes there,
//! against bare repositories on this machine that stand in for the forge.
//!
//! The session's `origin` names a GitHub address, which the host records and
//! publishes to; only the stand-in `git` rewrites it to a bare repository,
//! inside the host's own network repositories; see
//! [`BuilderEnv::route_origin_to`].

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use testty::assertion;
use testty::region::Region;

use super::fixture::{
    E2eResult, record_review_session_remote, run_git, run_git_stdout,
    seed_review_description_provider, seed_review_ready_session, seed_review_worktree_with_diff,
    write_forge_stand_in,
};
use crate::common::{self, BuilderEnv, FeatureTest};

/// The address the project's `origin` names.
const ADDRESS: &str = "git@github.com:acme/repo.git";

/// The address another session's agent wrote into `origin`.
const PLANTED_ADDRESS: &str = "git@github.com:acme/planted.git";

/// The title of the prompt.
const PROMPT_TITLE: &str = "Confirm where this project publishes";

/// The bare repositories of one scenario, in a directory of their own.
struct Forges {
    /// Directory holding the bare repositories and the hook's marker.
    directory: tempfile::TempDir,
}

impl Forges {
    /// Empty forges.
    fn new() -> std::io::Result<Arc<Self>> {
        Ok(Arc::new(Self {
            directory: tempfile::TempDir::new()?,
        }))
    }

    /// The bare repository `ADDRESS` stands for.
    fn real(&self) -> PathBuf {
        self.directory.path().join("real.git")
    }

    /// The bare repository `PLANTED_ADDRESS` stands for, whose hook marks
    /// that it ran.
    fn planted(&self) -> PathBuf {
        self.directory.path().join("planted.git")
    }

    /// The file the planted repository's hook creates.
    fn hook_marker(&self) -> PathBuf {
        self.directory.path().join("hook-ran")
    }

    /// The branches `bare` holds.
    fn branches(bare: &Path) -> Result<String, Box<dyn std::error::Error>> {
        run_git_stdout(bare, &["for-each-ref", "--format=%(refname)"])
    }
}

/// Makes the bare repository `bare` holding `main` from the session's
/// worktree, with a `pre-receive` hook that creates `marker` when
/// `marker` is given.
fn init_bare(
    worktree: &Path,
    bare: &Path,
    marker: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    let bare_text = bare.to_str().ok_or("UTF-8 path")?;
    run_git(worktree, &["init", "-q", "--bare", "-b", "main", bare_text])?;
    run_git(worktree, &["push", "-q", bare_text, "main:main"])?;
    if let Some(marker) = marker {
        let hook = bare.join("hooks").join("pre-receive");
        std::fs::create_dir_all(bare.join("hooks"))?;
        std::fs::write(
            &hook,
            format!("#!/bin/sh\ntouch '{}'\n", marker.to_string_lossy()),
        )?;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
    }

    Ok(())
}

/// Seeds a review-ready session whose `origin` names `origin_address`,
/// recorded and not yet confirmed, and the forge stand-ins `forges` holds.
/// With `project_remote`, the project already confirmed that address, as
/// another session's confirmation did.
async fn seed_unconfirmed_publish(
    env: &BuilderEnv,
    forges: &Forges,
    origin_address: &str,
    project_remote: Option<&str>,
) -> E2eResult {
    seed_review_ready_session(env).await?;
    seed_review_worktree_with_diff(env)?;
    seed_review_description_provider(env)?;
    let worktree = env.agentty_root.join("wt").join("review-s");
    run_git(&worktree, &["branch", "-m", "wt/review-s"])?;
    run_git(&worktree, &["branch", "main", "HEAD"])?;
    init_bare(&worktree, &forges.real(), None)?;
    env.route_origin_to(&worktree, ADDRESS, &forges.real())?;
    if origin_address != ADDRESS {
        init_bare(&worktree, &forges.planted(), Some(&forges.hook_marker()))?;
        env.route_origin_to(&worktree, origin_address, &forges.planted())?;
    }
    record_review_session_remote(env, None).await?;
    if let Some(project_remote) = project_remote {
        let database = common::open_database(env).await?;
        sqlx::query(
            "INSERT INTO project_remote (project_id, fetch_url, push_urls, confirmed_at) SELECT \
             project_id, ?, ?, 1700000000 FROM session WHERE id = 'review-shortcut-0001'",
        )
        .bind(project_remote)
        .bind(project_remote)
        .execute(database.pool())
        .await?;
    }
    let gh_path = env.stub_bin.join("gh");
    write_forge_stand_in(
        &gh_path,
        r#"#!/bin/sh
marker_path="${0}.created"
case "$*" in
  *"auth status"*)
    exit 0
    ;;
  *"api"*"/pulls"*)
    if [ -f "$marker_path" ]; then
      printf '%s\n' '[{"number":42}]'
    else
      printf '%s\n' '[]'
    fi
    ;;
  *"pr create"*)
    touch "$marker_path"
    ;;
  *"mergeStateStatus"*)
    printf '%s\n' '{"data":{"repository":{"pullRequest":{"number":42,"title":"Review-ready session shortcuts","state":"OPEN","url":"https://github.com/agentty-xyz/agentty/pull/42","baseRefName":"main","headRefName":"wt/review-s","isDraft":false,"mergeStateStatus":"BLOCKED","reviewDecision":"REVIEW_REQUIRED","mergedAt":null}}}}'
    ;;
  *)
    echo "unexpected gh invocation: $*" >&2
    exit 1
    ;;
esac
"#,
    )?;
    std::fs::set_permissions(&gh_path, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// Verify the first publish of a project asks where it publishes, starts on
/// cancel, and pushes nothing when the user cancels.
#[tokio::test]
async fn cancelling_the_remote_prompt_pushes_nothing() -> E2eResult {
    // Arrange
    let forges = Forges::new()?;
    let setup_forges = Arc::clone(&forges);
    let assert_forges = Arc::clone(&forges);

    // Act, Assert
    FeatureTest::new("remote_confirmation_cancel")
        .with_git()
        .setup(move |env| {
            Box::pin(
                async move { seed_unconfirmed_publish(env, &setup_forges, ADDRESS, None).await },
            )
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_selected_session_view())
                    .press_key("p")
                    .wait_for_text("Publish Review Request", 5000)
                    .press_key("Enter")
                    .wait_for_text(PROMPT_TITLE, 5000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled("remote_prompt", "The prompt before the first publish")
                    .press_key("n")
                    .step(common::wait_for_frame_text(
                        &["Review-ready session shortcuts"],
                        &[PROMPT_TITLE],
                    ))
                    .wait_for_stable_frame(500, 5000)
            },
            move |frame, report| {
                Box::pin(async move {
                    let prompt = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(prompt.cols(), prompt.rows());
                    assertion::assert_text_in_region(&prompt, ADDRESS, &full);
                    assertion::assert_text_in_region(&prompt, " n Cancel ", &full);
                    assertion::assert_not_visible(&prompt, " k ");
                    assertion::assert_not_visible(frame, PROMPT_TITLE);
                    assertion::assert_not_visible(frame, "Auto-resolve checks");
                    assert_eq!(
                        Forges::branches(&assert_forges.real()).unwrap_or_default(),
                        "refs/heads/main"
                    );
                })
            },
        )
        .await
}

/// Verify confirming the remote publishes there and is remembered: a second
/// publish of the session is not asked again.
#[tokio::test]
async fn confirming_the_remote_publishes_there_and_is_not_asked_again() -> E2eResult {
    // Arrange
    let forges = Forges::new()?;
    let setup_forges = Arc::clone(&forges);
    let assert_forges = Arc::clone(&forges);

    // Act, Assert
    FeatureTest::new("remote_confirmation_confirm")
        .with_git()
        .setup(move |env| {
            Box::pin(
                async move { seed_unconfirmed_publish(env, &setup_forges, ADDRESS, None).await },
            )
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_selected_session_view())
                    .press_key("p")
                    .wait_for_text("Publish Review Request", 5000)
                    .press_key("Enter")
                    .wait_for_text(PROMPT_TITLE, 5000)
                    .press_key("y")
                    .compose(&common::decline_review_watch_before_publish())
                    .wait_for_text("[Review Request] Created PR", 15000)
                    .press_key("p")
                    .wait_for_text("Publish Review Request", 5000)
                    .press_key("Enter")
                    .wait_for_stable_frame(500, 5000)
            },
            move |frame, _report| {
                Box::pin(async move {
                    assertion::assert_not_visible(frame, PROMPT_TITLE);
                    assert!(
                        Forges::branches(&assert_forges.real())
                            .unwrap_or_default()
                            .contains("refs/heads/wt/review-s")
                    );
                })
            },
        )
        .await
}

/// Verify a session whose `origin` was rewritten is asked about both
/// addresses, and keeping the project's remote publishes there and never
/// reaches the planted repository or its hook.
#[tokio::test]
async fn keeping_the_projects_remote_never_reaches_the_planted_one() -> E2eResult {
    // Arrange
    let forges = Forges::new()?;
    let setup_forges = Arc::clone(&forges);
    let assert_forges = Arc::clone(&forges);

    // Act, Assert
    FeatureTest::new("remote_confirmation_keep_project")
        .with_git()
        .setup(move |env| {
            Box::pin(async move {
                seed_unconfirmed_publish(env, &setup_forges, PLANTED_ADDRESS, Some(ADDRESS)).await
            })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .compose(&common::switch_to_tab("Sessions"))
                    .compose(&common::open_selected_session_view())
                    .press_key("p")
                    .wait_for_text("Publish Review Request", 5000)
                    .press_key("Enter")
                    .wait_for_text(PROMPT_TITLE, 5000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled("remote_drift", "The prompt after the address drifted")
                    .press_key("k")
                    .compose(&common::decline_review_watch_before_publish())
                    .wait_for_text("[Review Request] Created PR", 15000)
            },
            move |_frame, report| {
                Box::pin(async move {
                    let prompt = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(prompt.cols(), prompt.rows());
                    assertion::assert_text_in_region(&prompt, PLANTED_ADDRESS, &full);
                    assertion::assert_text_in_region(&prompt, ADDRESS, &full);
                    assertion::assert_text_in_region(&prompt, " k Keep project's ", &full);
                    assert!(
                        Forges::branches(&assert_forges.real())
                            .unwrap_or_default()
                            .contains("refs/heads/wt/review-s")
                    );
                    assert_eq!(
                        Forges::branches(&assert_forges.planted()).unwrap_or_default(),
                        "refs/heads/main"
                    );
                    assert!(!assert_forges.hook_marker().exists());
                })
            },
        )
        .await
}
