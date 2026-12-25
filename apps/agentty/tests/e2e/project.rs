//! Projects page E2E tests: project dashboard activity and summary data.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use ag_session::SettingName;
use testty::assertion;
use testty::frame::TerminalFrame;
use testty::locator::MatchedSpan;
use testty::proof::report::ProofReport;
use testty::region::Region;
use testty::step::Step;

use crate::common;
use crate::common::{BuilderEnv, FeatureTest};

#[tokio::test]
async fn test_relative_agentty_root_excludes_managed_worktrees()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange, Act, Assert
    FeatureTest::new("relative_agentty_root_excludes_managed_worktrees")
        .with_git()
        .env("AGENTTY_ROOT", "managed-root")
        .setup(|env| {
            Box::pin(async move {
                let root = env.workdir.join("managed-root");
                std::fs::create_dir_all(root.join("wt/session/.git"))?;
                let database = common::open_fixture_database(&root.join("db/agentty.db")).await?;
                database
                    .settings()
                    .upsert_setting(SettingName::ProjectDiscoveryPromptSeen, "true")
                    .await?;
                database.pool().close().await;

                Ok(())
            })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("a")
                    .wait_for_text("Add project", 5000)
                    .write_text("~/test-project/managed-root/wt/session")
                    .press_key("Enter")
                    .wait_for_text("session worktrees", 5000)
                    .capture_labeled("rejected", "Managed worktree cannot be registered")
                    .press_key("Esc")
                    .step(common::wait_for_frame_text(&["Agentty"], &["Add project"]))
                    .press_key("d")
                    .wait_for_text("Discover projects in folder", 5000)
                    .write_text("~/test-project")
                    .press_key("Enter")
                    .wait_for_text("Select repositories to add", 10000)
                    .wait_for_stable_frame(300, 5000)
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    // The popup truncates the temp path, so count candidate
                    // rows: only the project repository, not its managed
                    // worktree, is offered.
                    assert_eq!(
                        frame.find_text("[ ]").len(),
                        1,
                        "discovery must offer only the project repository"
                    );
                    assertion::assert_not_visible(frame, "wt/session");
                    let capture = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "rejected")
                        .expect("rejection capture");
                    let rejection = common::frame_from_capture(capture);
                    assertion::assert_text_in_region(&rejection, "session worktrees", &full);
                })
            },
        )
        .await?;

    Ok(())
}

/// Emulates a database created by launching an older version in a subdirectory.
async fn seed_legacy_subdirectory(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    let legacy = env.workdir.join("legacy-subdir");
    std::fs::create_dir_all(&legacy)?;
    let database = common::open_database(env).await?;
    let legacy_id = database
        .projects()
        .upsert_project(&legacy.to_string_lossy(), None)
        .await?;
    database
        .sessions()
        .insert_session(
            "legacy-session",
            "claude-haiku-5-5",
            "main",
            "Review",
            legacy_id,
        )
        .await?;
    database
        .sessions()
        .update_session_title("legacy-session", "Legacy history")
        .await?;
    database
        .settings()
        .upsert_project_setting(legacy_id, SettingName::LaunchConfiguration, "legacy-launch")
        .await?;
    std::fs::create_dir_all(
        crate::test_support::session_folder(&env.agentty_root.join("wt"), "legacy-session")
            .join(".agentty"),
    )?;

    Ok(())
}

#[tokio::test]
async fn test_upgrade_opens_legacy_subdirectory_history() -> Result<(), Box<dyn std::error::Error>>
{
    // Arrange, Act, Assert
    FeatureTest::new("upgrade_opens_legacy_subdirectory_history")
        .with_git()
        .setup(|env| Box::pin(seed_legacy_subdirectory(env)))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("legacy-subdir", 5000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("Legacy history", 5000)
                    .capture_labeled("history", "Legacy project sessions remain accessible")
                    .compose(&common::switch_to_tab("Settings"))
                    .wait_for_stable_frame(300, 5000)
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "legacy-launch", &full);
                    assertion::assert_text_in_region(frame, "legacy-subdir", &full);
                    let capture = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "history")
                        .expect("history capture");
                    let history = common::frame_from_capture(capture);
                    assertion::assert_text_in_region(&history, "Legacy history", &full);
                })
            },
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn test_non_repository_launch_stays_out_of_project_switcher()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange, Act, Assert
    FeatureTest::new("non_repository_launch_stays_out_of_project_switcher")
        .setup(|env| {
            Box::pin(async move {
                std::fs::create_dir_all(env.home_dir.join("added-repo/.git"))?;
                Ok(())
            })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("a")
                    .wait_for_text("Add project", 5000)
                    .write_text("~/added-repo")
                    .press_key("Enter")
                    .wait_for_text("added-repo", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_active_project("added-repo"))
                    .press_key("p")
                    .wait_for_text("Switch project", 5000)
                    .wait_for_stable_frame(300, 5000)
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "added-repo", &full);
                    assertion::assert_not_visible(frame, "test-project");
                })
            },
        )
        .await?;

    Ok(())
}

/// Configures two local upstreams and delays each sync's read of its
/// remote branch long enough to prove navigation and concurrent syncs of
/// two projects remain non-modal.
///
/// The first project's pull outlasts the second project's whole sync, so a
/// serialized sync queue cannot show the second project syncing while the
/// first one still runs. A sync reads the branch with `ls-remote --heads`
/// from a host-owned repository that takes the project's objects, which
/// names the project; the background fetch, which lists every branch, is
/// not delayed.
async fn seed_delayed_project_sync(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    common::seed_second_project(env).await?;

    let origin = env.agentty_root.join("project-sync-origin.git");
    configure_local_upstream(&env.workdir, &origin)?;
    env.route_origin_to(&env.workdir, "ssh://git.invalid/project.git", &origin)?;
    common::seed_confirmed_project_remote(env, &env.workdir, "ssh://git.invalid/project.git")
        .await?;
    let second_project_dir = env
        .workdir
        .parent()
        .ok_or("missing temp root for second project")?
        .join("zeta-project");
    let second_origin = env.agentty_root.join("second-project-sync-origin.git");
    configure_local_upstream(&second_project_dir, &second_origin)?;
    env.route_origin_to(
        &second_project_dir,
        "ssh://git.invalid/second-project.git",
        &second_origin,
    )?;
    common::seed_confirmed_project_remote(
        env,
        &second_project_dir,
        "ssh://git.invalid/second-project.git",
    )
    .await?;

    env.install_git_stub(
        r#"case " $* " in
  *" ls-remote "*" --heads "*)
    case "$GIT_OBJECT_DIRECTORY" in
      *zeta-project*) sleep 2 ;;
      *) sleep 12 ;;
    esac
    ;;
esac
"#,
    )?;

    Ok(())
}

/// Creates a bare local remote and publishes one test project's `main` branch.
fn configure_local_upstream(
    project_dir: &Path,
    origin: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(origin)?;
    run_git(origin, &["init", "--bare", "."])?;
    let origin_path = origin.to_string_lossy().into_owned();
    run_git(
        project_dir,
        &["remote", "add", "origin", origin_path.as_str()],
    )?;
    run_git(project_dir, &["push", "--set-upstream", "origin", "main"])?;

    Ok(())
}

/// Runs one Git command with deterministic test identity.
fn run_git(working_directory: &Path, args: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let status = Command::new("git")
        .args(args)
        .current_dir(working_directory)
        .env("GIT_AUTHOR_NAME", "Agentty Test")
        .env("GIT_AUTHOR_EMAIL", "agentty@example.com")
        .env("GIT_COMMITTER_NAME", "Agentty Test")
        .env("GIT_COMMITTER_EMAIL", "agentty@example.com")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(format!("git {} failed with {status}", args.join(" ")).into());
    }

    Ok(())
}

/// Verifies that session creation is rejected in-app during project sync.
fn verify_session_creation_blocked(report: &ProofReport) -> Result<(), &'static str> {
    let capture = report
        .captures
        .iter()
        .find(|capture| capture.label == "session_creation_blocked")
        .ok_or("missing blocked session creation capture")?;
    let frame = common::frame_from_capture(capture);
    let full = Region::full(frame.cols(), frame.rows());
    assertion::assert_text_in_region(&frame, "Session creation unavailable", &full);
    assertion::assert_text_in_region(&frame, "is synchronizing main", &full);

    Ok(())
}

/// Verify that the Projects tab lists the registered git project name and
/// branch from the temp workdir and shows dashboard activity plus work stats.
///
/// Agentty auto-registers the current git working directory as a project on
/// startup. The test creates a `test-project` repository and asserts that
/// the project name appears in the project list.
#[tokio::test]
async fn projects_page_shows_cwd() {
    // Arrange, Act, Assert
    FeatureTest::new("projects_cwd")
        .with_git()
        .setup(|env| Box::pin(common::seed_projects_startup_tab(env)))
        .zola(
            "Project dashboard",
            "See project activity and switch between registered projects.",
            90,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("claude 0.0.1-updated", 10000)
                    .wait_for_text("codex 0.0.1-updated", 10000)
                    .viewing_pause_ms(3000)
                    .capture_labeled("projects", "Projects page with registered project")
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "Activity", &full);
                    assertion::assert_text_in_region(frame, "Branch", &full);
                    assertion::assert_text_in_region(frame, "Sessions", &full);
                    assertion::assert_text_in_region(frame, "Work Pace", &full);
                    assertion::assert_text_in_region(frame, "Agent CLIs", &full);
                    assertion::assert_text_in_region(frame, "claude", &full);
                    assertion::assert_text_in_region(frame, "0.0.1-updated", &full);
                    assertion::assert_text_in_region(frame, "codex 0.0.1-updated", &full);
                    assertion::assert_not_visible(frame, "gemini 0.");
                    assertion::assert_text_in_region(frame, "Tokens In", &full);
                    assertion::assert_text_in_region(frame, "Out", &full);
                    assertion::assert_not_visible(frame, "Version");
                    assertion::assert_not_visible(frame, "Agentty is an ADE");
                    assertion::assert_not_visible(frame, "Last Opened");
                    assertion::assert_text_in_region(frame, "Active", &full);
                    assertion::assert_text_in_region(frame, "test-project", &full);
                    assertion::assert_text_in_region(frame, "main", &full);
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify that `p` on the Sessions tab opens the MRU-ordered project switcher
/// popup and that selecting another project switches the active project
/// without leaving the Sessions view.
///
/// The test seeds a second registered project (`zeta-project`) that was never
/// opened, so the active `test-project` stays first in MRU order and the
/// seeded project sorts below it even when both projects receive the same
/// pinned last-opened timestamp. The scenario starts on a pre-persisted
/// Sessions tab and toggles the active project there and back, so the follow-up
/// VHS recording replays against the same MRU order as the assertion run.
#[tokio::test]
async fn test_project_switcher() {
    // Arrange, Act, Assert
    FeatureTest::new("project_switcher")
        .with_git()
        .setup(|env| Box::pin(async move { common::seed_second_project(env).await }))
        .zola(
            "Project switcher",
            "Switch the active project from the Sessions view with a quick MRU popup.",
            91,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .viewing_pause_ms(1500)
                    .press_key("p")
                    .wait_for_text("Switch project", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .capture_labeled("switcher", "MRU project switcher popup")
                    .press_key("j")
                    .viewing_pause_ms(1000)
                    .press_key("Enter")
                    // The footer path is the only switch-specific text the
                    // published recording can wait for: the popup lists bare
                    // project names too.
                    .wait_for_text("~/zeta-project", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled("switched", "Sessions view scoped to the switched project")
                    .press_key("p")
                    .wait_for_text("Switch project", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(1500)
                    .press_key("Enter")
                    .wait_for_text("~/test-project", 5000)
                    .wait_for_stable_frame(300, 5000)
                    .viewing_pause_ms(2000)
                    .capture_labeled(
                        "switched_back",
                        "Sessions view restored to the first project",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    assert_active_project_centered(frame, "test-project");
                    assertion::assert_not_visible(frame, "Project:");
                    assertion::assert_not_visible(frame, "Switch project");

                    let popup_capture = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "switcher")
                        .expect("missing switcher capture");
                    let popup_frame = common::frame_from_capture(popup_capture);
                    let popup_region = Region::full(popup_frame.cols(), popup_frame.rows());
                    assertion::assert_text_in_region(&popup_frame, "Switch project", &popup_region);
                    assertion::assert_text_in_region(&popup_frame, "* test-project", &popup_region);
                    assertion::assert_text_in_region(&popup_frame, "zeta-project", &popup_region);

                    let switched_capture = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "switched")
                        .expect("missing switched capture");
                    let switched_frame = common::frame_from_capture(switched_capture);
                    assert_active_project_centered(&switched_frame, "zeta-project");
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Asserts the top status bar shows `project_name` as the active project,
/// centered within a column of the top row's middle.
fn assert_active_project_centered(frame: &TerminalFrame, project_name: &str) {
    let top_row = Region::top_row(frame.cols());
    assertion::assert_text_in_region(frame, project_name, &top_row);

    let row_center = frame.cols() / 2;
    let name_centers = frame
        .find_text_in_region(project_name, &top_row)
        .into_iter()
        .map(|name_match| name_match.rect.col + name_match.rect.width / 2)
        .collect::<Vec<_>>();
    assert!(
        name_centers
            .iter()
            .any(|name_center| name_center.abs_diff(row_center) <= 1),
        "project name must be centered in the top row: centers {name_centers:?}, row center \
         {row_center}"
    );
}

/// Verify explicit project sync reports progress in the status bar while tab
/// navigation remains available, then syncs another project while the first
/// one still syncs, with each project's status bar showing only its own sync.
#[tokio::test]
async fn test_project_sync_non_modal() {
    // Arrange
    let clock_directory = tempfile::tempdir().expect("clock fixture directory");
    let clock_file = clock_directory.path().join("advance");
    std::fs::write(&clock_file, "0").expect("initial clock advance");

    // Act, Assert
    FeatureTest::new("project_sync_non_modal")
        .with_git()
        .env("AGENTTY_CLOCK_ADVANCE_FILE", clock_file.to_string_lossy())
        .setup(|env| Box::pin(async move { seed_delayed_project_sync(env).await }))
        .zola(
            "Non-modal project sync",
            "Keep navigating while Agentty safely synchronizes the project branch.",
            92,
        )
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("s")
                    .wait_for_text("Syncing test-project/main...", 5000)
                    .capture_labeled(
                        "syncing_while_navigating",
                        "Sessions tab remains interactive during project sync",
                    )
                    .press_key("a")
                    .wait_for_text("Regular", 5000)
                    .press_key("Enter")
                    .wait_for_text("Session creation unavailable", 5000)
                    .capture_labeled(
                        "session_creation_blocked",
                        "Session creation is safely blocked without exiting Agentty",
                    )
                    .press_key("Enter")
                    .wait_for_text("Sessions", 5000)
                    .press_key("p")
                    .wait_for_text("Switch project", 5000)
                    .press_key("j")
                    .press_key("Enter")
                    .wait_for_text("~/zeta-project", 5000)
                    .press_key("s")
                    .wait_for_text("Syncing zeta-project/main...", 5000)
                    .capture_labeled(
                        "other_project_sync",
                        "Another project syncs and shows only its own status",
                    )
                    .press_key("p")
                    .wait_for_text("Switch project", 5000)
                    .press_key("Enter")
                    .wait_for_text("~/test-project", 5000)
                    .wait_for_text("Syncing test-project/main...", 5000)
                    .capture_labeled(
                        "first_project_still_syncing",
                        "The first project keeps syncing while the other project syncs",
                    )
                    .wait_for_text("Synced test-project/main", 20_000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled(
                        "sync_complete",
                        "Project sync completes in the status bar without a popup",
                    )
                    .viewing_pause_ms(10_500)
                    .step(Step::eventually(
                        Duration::from_secs(2),
                        Duration::from_millis(20),
                        move |frame| match std::fs::write(&clock_file, "10500") {
                            Ok(()) => {
                                assertion::match_not_visible(frame, "Synced test-project/main")
                            }
                            Err(error) => assertion::match_text_in_region(
                                frame,
                                &format!("Clock advance written ({error})"),
                                &Region::full(frame.cols(), frame.rows()),
                            ),
                        },
                    ))
                    .capture_labeled(
                        "sync_status_expired",
                        "The status bar clears the sync status",
                    )
            },
            |frame, report| {
                Box::pin(async move {
                    // Assert
                    assert_project_sync_non_modal(frame, report)
                        .expect("feature captures should exist");
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// Verify a staged draft cannot materialize its worktree while project sync
/// owns the base checkout.
#[tokio::test]
async fn project_sync_blocks_staged_draft_start() {
    // Arrange, Act, Assert
    FeatureTest::new("project_sync_blocks_staged_draft_start")
        .with_git()
        .setup(|env| Box::pin(async move { seed_delayed_project_sync(env).await }))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("a")
                    .wait_for_text("Regular", 5000)
                    .press_key("Down")
                    .press_key("Enter")
                    .wait_for_text("Enter: stage draft", 5000)
                    .write_text("Start after project sync")
                    .press_key("Enter")
                    .step(common::wait_for_session_view())
                    .compose(&common::return_to_session_list())
                    .press_key("s")
                    .wait_for_text("Syncing test-project/main...", 5000)
                    .press_key("Enter")
                    .wait_for_text("Draft Session", 5000)
                    .press_key("s")
                    .wait_for_text("[Start Error]", 5000)
                    .capture_labeled("start_error", "Draft start is blocked during project sync")
                    .press_key("?")
                    .wait_for_text("s: Start stage", 5000)
            },
            |frame, report| {
                Box::pin(async move {
                    let start_error = common::frame_from_capture(&report.captures[0]);
                    let start_error_full = Region::full(start_error.cols(), start_error.rows());
                    assertion::assert_text_in_region(
                        &start_error,
                        "[Start Error]",
                        &start_error_full,
                    );
                    assertion::assert_text_in_region(
                        &start_error,
                        "is synchronizing",
                        &start_error_full,
                    );

                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "s: Start stage", &full);
                })
            },
        )
        .await
        .expect("feature test failed");
}

/// The address the project's `origin` names and the user confirmed.
const CONFIRMED_ADDRESS: &str = "ssh://git.invalid/project.git";

/// The address another session's agent wrote into `origin`.
const PLANTED_ADDRESS: &str = "ssh://git.invalid/planted.git";

/// The title of the prompt that confirms the project's remote.
const REMOTE_PROMPT_TITLE: &str = "Confirm where this project publishes";

/// Seeds a project whose `origin` names [`CONFIRMED_ADDRESS`], a bare
/// repository inside `forges`, with one local commit the upstream lacks.
fn seed_project_origin(env: &BuilderEnv, forges: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let confirmed = forges.join("confirmed.git");
    configure_local_upstream(&env.workdir, &confirmed)?;
    env.route_origin_to(&env.workdir, CONFIRMED_ADDRESS, &confirmed)?;
    run_git(
        &env.workdir,
        &["commit", "--allow-empty", "-m", "Local work"],
    )?;

    Ok(())
}

/// Seeds a project the user confirmed [`CONFIRMED_ADDRESS`] for, whose
/// `origin` an agent then pointed at [`PLANTED_ADDRESS`], a bare repository
/// inside `forges` whose `pre-receive` hook creates the file
/// `forges/hook-ran`.
async fn seed_planted_project_origin(
    env: &BuilderEnv,
    forges: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    seed_project_origin(env, forges)?;
    common::seed_confirmed_project_remote(env, &env.workdir, CONFIRMED_ADDRESS).await?;
    let planted = forges.join("planted.git");
    std::fs::create_dir_all(&planted)?;
    run_git(&planted, &["init", "--bare", "-b", "main", "."])?;
    let hook = planted.join("hooks").join("pre-receive");
    std::fs::create_dir_all(planted.join("hooks"))?;
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\ntouch '{}'\n",
            forges.join("hook-ran").to_string_lossy()
        ),
    )?;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))?;
    env.route_origin_to(&env.workdir, PLANTED_ADDRESS, &planted)?;

    Ok(())
}

/// Reads the output of one Git command in `working_directory`.
fn git_output(
    working_directory: &Path,
    args: &[&str],
) -> Result<String, Box<dyn std::error::Error>> {
    let output = Command::new("git")
        .args(args)
        .current_dir(working_directory)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        return Err(format!("git {} failed with {}", args.join(" "), output.status).into());
    }

    Ok(String::from_utf8(output.stdout)?.trim().to_string())
}

/// Verify the first sync of a project asks where it publishes, that
/// confirming syncs with the address `origin` names, and that the project is
/// not asked again.
#[tokio::test]
async fn confirming_the_origin_syncs_the_project_and_is_not_asked_again()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let forges = Arc::new(tempfile::TempDir::new()?);
    let setup_forges = Arc::clone(&forges);
    let assert_forges = Arc::clone(&forges);

    // Act, Assert
    FeatureTest::new("project_sync_confirm_origin")
        .with_git()
        .setup(move |env| {
            let forges = Arc::clone(&setup_forges);

            Box::pin(async move { seed_project_origin(env, forges.path()) })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("s")
                    .wait_for_text(REMOTE_PROMPT_TITLE, 5000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled(
                        "first_sync",
                        "The first sync asks about the project's origin",
                    )
                    .compose(&common::confirm_remote_before_publish())
                    .wait_for_text("Synced test-project/main: 0 pulled, 1 pushed", 20_000)
                    .press_key("s")
                    // Only a second sync that nothing asked about reports that
                    // no commit was left to push.
                    .wait_for_text("Synced test-project/main: 0 pulled, 0 pushed", 20_000)
            },
            move |frame, report| {
                let forges = Arc::clone(&assert_forges);

                Box::pin(async move {
                    let prompt = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(prompt.cols(), prompt.rows());
                    assertion::assert_text_in_region(&prompt, REMOTE_PROMPT_TITLE, &full);
                    assertion::assert_text_in_region(&prompt, CONFIRMED_ADDRESS, &full);
                    assertion::assert_text_in_region(&prompt, " n Cancel ", &full);
                    assertion::assert_not_visible(&prompt, " k ");
                    assertion::assert_not_visible(frame, REMOTE_PROMPT_TITLE);
                    assert_eq!(
                        git_output(
                            &forges.path().join("confirmed.git"),
                            &["rev-list", "--count", "main"]
                        )
                        .expect("the confirmed repository counts its commits"),
                        "2"
                    );
                })
            },
        )
        .await
}

/// Verify cancelling the first sync's question syncs nothing: the project's
/// upstream keeps its commits and the status bar shows no sync.
#[tokio::test]
async fn cancelling_the_origin_question_syncs_nothing() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let forges = Arc::new(tempfile::TempDir::new()?);
    let setup_forges = Arc::clone(&forges);
    let assert_forges = Arc::clone(&forges);

    // Act, Assert
    FeatureTest::new("project_sync_cancel_origin")
        .with_git()
        .setup(move |env| {
            let forges = Arc::clone(&setup_forges);

            Box::pin(async move { seed_project_origin(env, forges.path()) })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("s")
                    .wait_for_text(REMOTE_PROMPT_TITLE, 5000)
                    .press_key("n")
                    .step(common::wait_for_frame_text(
                        &["Agentty"],
                        &[REMOTE_PROMPT_TITLE],
                    ))
                    .wait_for_stable_frame(500, 5000)
            },
            move |frame, _report| {
                let forges = Arc::clone(&assert_forges);

                Box::pin(async move {
                    assertion::assert_not_visible(frame, REMOTE_PROMPT_TITLE);
                    assertion::assert_not_visible(frame, "Syncing test-project/main");
                    assertion::assert_not_visible(frame, "Synced test-project/main");
                    assert_eq!(
                        git_output(
                            &forges.path().join("confirmed.git"),
                            &["rev-list", "--count", "main"]
                        )
                        .expect("the confirmed repository counts its commits"),
                        "1"
                    );
                })
            },
        )
        .await
}

/// Verify a project whose `origin` an agent rewrote is asked about both
/// addresses before a sync, and keeping the confirmed remote syncs with it
/// and never reaches the planted repository or its hook.
#[tokio::test]
async fn keeping_the_confirmed_remote_never_syncs_with_the_planted_origin()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let forges = Arc::new(tempfile::TempDir::new()?);
    let setup_forges = Arc::clone(&forges);
    let assert_forges = Arc::clone(&forges);

    // Act, Assert
    FeatureTest::new("project_sync_keep_confirmed_remote")
        .with_git()
        .setup(move |env| {
            let forges = Arc::clone(&setup_forges);

            Box::pin(async move { seed_planted_project_origin(env, forges.path()).await })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("s")
                    .wait_for_text(REMOTE_PROMPT_TITLE, 5000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled("origin_drift", "The prompt after the origin drifted")
                    .press_key("k")
                    .wait_for_text("Synced test-project/main", 20_000)
            },
            move |_frame, report| {
                let forges = Arc::clone(&assert_forges);

                Box::pin(async move {
                    let prompt = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(prompt.cols(), prompt.rows());
                    assertion::assert_text_in_region(&prompt, PLANTED_ADDRESS, &full);
                    assertion::assert_text_in_region(&prompt, CONFIRMED_ADDRESS, &full);
                    assertion::assert_text_in_region(&prompt, " k Keep project's ", &full);
                    assert_eq!(
                        git_output(
                            &forges.path().join("confirmed.git"),
                            &["rev-list", "--count", "main"]
                        )
                        .expect("the confirmed repository counts its commits"),
                        "2"
                    );
                    assert_eq!(
                        git_output(&forges.path().join("planted.git"), &["for-each-ref"])
                            .expect("the planted repository lists its refs"),
                        ""
                    );
                    assert!(
                        !forges.path().join("hook-ran").exists(),
                        "the planted hook never ran"
                    );
                })
            },
        )
        .await
}

/// Verify the background fetch does not reach a planted `origin` and says so
/// once in the status bar: the project's ahead/behind counts stay unknown
/// and the planted repository's hook never runs.
#[tokio::test]
async fn the_background_fetch_skips_an_origin_that_is_not_confirmed()
-> Result<(), Box<dyn std::error::Error>> {
    // Arrange
    let forges = Arc::new(tempfile::TempDir::new()?);
    let setup_forges = Arc::clone(&forges);
    let assert_forges = Arc::clone(&forges);

    // Act, Assert
    FeatureTest::new("project_fetch_skips_unconfirmed_origin")
        .with_git()
        .setup(move |env| {
            let forges = Arc::clone(&setup_forges);

            Box::pin(async move { seed_planted_project_origin(env, forges.path()).await })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Sync blocked for test-project/main: origin", 10_000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled("fetch_skipped", "The status bar says the fetch skipped")
            },
            move |_frame, report| {
                let forges = Arc::clone(&assert_forges);

                Box::pin(async move {
                    let skipped = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(skipped.cols(), skipped.rows());
                    assertion::assert_text_in_region(&skipped, "origin not confirmed", &full);
                    assert!(
                        !forges.path().join("hook-ran").exists(),
                        "the planted hook never ran"
                    );
                })
            },
        )
        .await
}

/// Checks the captured states for this feature journey.
fn assert_project_sync_non_modal(
    frame: &testty::frame::TerminalFrame,
    report: &testty::proof::report::ProofReport,
) -> Result<(), &'static str> {
    assertion::assert_not_visible(frame, "Synced test-project/main");
    assertion::assert_not_visible(frame, "Syncing test-project/main");
    assertion::assert_not_visible(frame, "zeta-project/main");
    assertion::assert_not_visible(frame, "Sync complete");

    let complete_capture = report
        .captures
        .iter()
        .find(|capture| capture.label == "sync_complete")
        .ok_or("missing completed sync capture")?;
    let complete_frame = common::frame_from_capture(complete_capture);
    let complete_full = Region::full(complete_frame.cols(), complete_frame.rows());
    assertion::assert_text_in_region(&complete_frame, "Synced test-project/main", &complete_full);
    assertion::assert_not_visible(&complete_frame, "zeta-project/main");

    let syncing_capture = report
        .captures
        .iter()
        .find(|capture| capture.label == "syncing_while_navigating")
        .ok_or("missing in-progress sync capture")?;
    let syncing_frame = common::frame_from_capture(syncing_capture);
    let syncing_full = Region::full(syncing_frame.cols(), syncing_frame.rows());
    assertion::assert_text_in_region(
        &syncing_frame,
        "Syncing test-project/main...",
        &syncing_full,
    );
    assertion::assert_text_in_region(&syncing_frame, "Sessions", &syncing_full);
    assertion::assert_not_visible(&syncing_frame, "Sync in progress");

    verify_session_creation_blocked(report)?;

    let other_project_capture = report
        .captures
        .iter()
        .find(|capture| capture.label == "other_project_sync")
        .ok_or("missing other project sync capture")?;
    let other_project_frame = common::frame_from_capture(other_project_capture);
    let other_project_full = Region::full(other_project_frame.cols(), other_project_frame.rows());
    assertion::assert_text_in_region(
        &other_project_frame,
        "Syncing zeta-project/main...",
        &other_project_full,
    );
    assertion::assert_not_visible(&other_project_frame, "test-project/main");

    let still_syncing_capture = report
        .captures
        .iter()
        .find(|capture| capture.label == "first_project_still_syncing")
        .ok_or("missing first project still syncing capture")?;
    let still_syncing_frame = common::frame_from_capture(still_syncing_capture);
    let still_syncing_full = Region::full(still_syncing_frame.cols(), still_syncing_frame.rows());
    assertion::assert_text_in_region(
        &still_syncing_frame,
        "Syncing test-project/main...",
        &still_syncing_full,
    );
    assertion::assert_not_visible(&still_syncing_frame, "zeta-project/main");

    Ok(())
}

/// Enables the real first-run invitation without changing other PTY fixtures.
async fn seed_discovery_invitation(env: &BuilderEnv) -> Result<(), Box<dyn std::error::Error>> {
    common::open_database(env)
        .await?
        .settings()
        .upsert_setting(ag_session::SettingName::ProjectDiscoveryPromptSeen, "false")
        .await?;
    std::fs::create_dir_all(env.home_dir.join("discover-me/.git"))?;

    Ok(())
}

/// Identifies the selected `label` button without matching a bold home-path
/// substring.
fn selected_discovery_choice(frame: &TerminalFrame, label: &str) -> Option<MatchedSpan> {
    let title = frame
        .find_text("Discover repositories?")
        .into_iter()
        .next()?;

    frame
        .find_text(label)
        .into_iter()
        .find(|choice| choice.style.bold() && choice.background == title.foreground)
}

#[test]
fn test_project_discovery_no_locator_ignores_bold_paths() {
    // Arrange
    let frame = TerminalFrame::new(
        80,
        4,
        b"\x1b[1;38;2;1;2;3mDiscover repositories?\r\n/home/ No /fixture\x1b[0m\r\n Yes \
          \x1b[1;38;2;4;5;6;48;2;1;2;3m No \x1b[0m |",
    );

    // Act
    let selected = selected_discovery_choice(&frame, " No ").expect("selected No button");

    // Assert
    assert_eq!(frame.find_text(" No ").len(), 2);
    assert_eq!(selected.rect.row, 2);
    assert_eq!(selected.rect.col, 5);
}

#[tokio::test]
async fn test_project_discovery_startup_skip() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange, Act, Assert
    FeatureTest::new("project_discovery_startup_skip")
        .with_terminal_size(120, 40)
        .with_git()
        .setup(|env| Box::pin(seed_discovery_invitation(env)))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Discover repositories?", 5000)
                    .capture_labeled("invitation", "Home discovery requires consent")
                    .press_key("Right")
                    .press_key("Enter")
                    .step(common::wait_for_frame_text(
                        &["Agentty"],
                        &["Discover repositories?"],
                    ))
                    .wait_for_stable_frame(300, 5000)
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_not_visible(frame, "Discover repositories?");
                    assertion::assert_not_visible(frame, "discover-me");
                    let capture = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "invitation")
                        .expect("invitation capture");
                    let invitation = common::frame_from_capture(capture);
                    assertion::assert_text_in_region(&invitation, "macOS folder-access", &full);
                    assertion::assert_text_in_region(&invitation, "prompts.", &full);
                    assertion::assert_text_in_region(&invitation, "Yes", &full);
                    assertion::assert_text_in_region(&invitation, "No", &full);
                    assertion::assert_not_visible(&invitation, "Enter: confirm");
                    assertion::assert_not_visible(&invitation, "n/Esc: skip");
                    let title = invitation.find_text("Discover repositories?")[0].rect;
                    let border = invitation.row_text(title.row);
                    let left = border
                        .chars()
                        .position(|cell| cell == '╭')
                        .expect("left border");
                    let right = border
                        .chars()
                        .position(|cell| cell == '╮')
                        .expect("right border");
                    assert_eq!(right - left + 1, 70);
                    assert_eq!(left, 25);
                    let question = invitation.find_text("Discover Git repositories")[0].rect;
                    assert_eq!(question.row, title.row + 3, "two blank rows above content");
                    for row in title.row + 1..question.row {
                        assert!((26..94).all(|column| invitation.cell_text(row, column) == " "));
                    }
                    let path_row = question.row + 1;
                    assert!(
                        invitation
                            .cell_style(path_row, 28)
                            .expect("path style")
                            .bold()
                    );
                    assert_eq!(
                        invitation.fg_color(path_row, 28),
                        invitation.fg_color(title.row, title.col)
                    );
                    let yes = selected_discovery_choice(&invitation, " Yes ")
                        .expect("selected Yes button");
                    assert_eq!(invitation.cell_text(yes.rect.row + 2, 25), "╰");
                    assert!(yes.rect.row + 3 - title.row < 20, "popup fits its content");
                })
            },
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn test_project_discovery_startup_short_viewport() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange, Act, Assert
    FeatureTest::new("project_discovery_startup_short_viewport")
        .with_terminal_size(80, 11)
        .with_git()
        .setup(|env| Box::pin(seed_discovery_invitation(env)))
        .run(
            |scenario| {
                scenario
                    .wait_for_text("Discover repositories?", 30000)
                    .wait_for_stable_frame(300, 5000)
                    .capture_labeled(
                        "short_invitation",
                        "Choices remain visible in a short terminal",
                    )
                    .press_key("Esc")
                    .step(common::wait_for_frame_text(
                        &["Agentty"],
                        &["Discover repositories?"],
                    ))
            },
            |frame, report| {
                Box::pin(async move {
                    assertion::assert_not_visible(frame, "Discover repositories?");
                    let capture = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "short_invitation")
                        .expect("short invitation capture");
                    let invitation = common::frame_from_capture(capture);
                    let full = Region::full(invitation.cols(), invitation.rows());
                    for expected in ["Yes", "No"] {
                        assertion::assert_text_in_region(&invitation, expected, &full);
                    }
                    assert!(selected_discovery_choice(&invitation, " Yes ").is_some());
                })
            },
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn test_project_discovery_startup_accept_and_select() -> Result<(), Box<dyn std::error::Error>>
{
    // Arrange, Act, Assert
    FeatureTest::new("project_discovery_startup_accept_and_select")
        .with_git()
        .setup(|env| Box::pin(seed_discovery_invitation(env)))
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Discover repositories?", 5000)
                    .press_key("y")
                    .wait_for_text("Select repositories to add", 10000)
                    .capture_labeled("results", "No repositories are selected automatically")
                    .press_key("Space")
                    .wait_for_text("[x]", 5000)
                    .press_key("Enter")
                    // The dialog stays until the selection is saved, so a stable
                    // frame can still show it.
                    .step(common::wait_for_frame_text(
                        &["discover-me"],
                        &["Select repositories to add"],
                    ))
            },
            |frame, report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "discover-me", &full);
                    assertion::assert_not_visible(frame, "Select repositories to add");
                    let capture = report
                        .captures
                        .iter()
                        .find(|capture| capture.label == "results")
                        .expect("results capture");
                    let results = common::frame_from_capture(capture);
                    assertion::assert_text_in_region(&results, "[ ]", &full);
                })
            },
        )
        .await?;

    Ok(())
}

#[tokio::test]
async fn test_project_discovery_add_and_chosen_folder() -> Result<(), Box<dyn std::error::Error>> {
    // Arrange, Act, Assert
    FeatureTest::new("project_discovery_add_and_chosen_folder")
        .with_git()
        .setup(|env| {
            Box::pin(async move {
                std::fs::create_dir_all(env.home_dir.join("added-repo/.git"))?;
                std::fs::create_dir_all(env.home_dir.join("chosen/found-repo/.git"))?;
                std::fs::create_dir_all(env.home_dir.join("outside-scope/.git"))?;
                Ok(())
            })
        })
        .run(
            |scenario| {
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .press_key("a")
                    .wait_for_text("Add project", 5000)
                    .write_text("~/added-repo")
                    .press_key("Enter")
                    // The path typed into the dialog also names the repository.
                    .step(common::wait_for_frame_text(
                        &["added-repo"],
                        &["Add project"],
                    ))
                    .press_key("d")
                    .wait_for_text("Discover projects in folder", 5000)
                    .write_text("~/chosen")
                    .press_key("Enter")
                    .wait_for_text("Select repositories to add", 10000)
                    .press_key("Space")
                    .wait_for_text("[x]", 5000)
                    .press_key("Enter")
                    .step(common::wait_for_frame_text(
                        &["found-repo"],
                        &["Select repositories to add"],
                    ))
            },
            |frame, _report| {
                Box::pin(async move {
                    let full = Region::full(frame.cols(), frame.rows());
                    assertion::assert_text_in_region(frame, "added-repo", &full);
                    assertion::assert_text_in_region(frame, "found-repo", &full);
                    assertion::assert_not_visible(frame, "outside-scope");
                })
            },
        )
        .await?;

    Ok(())
}
