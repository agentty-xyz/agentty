//! The question that asks to allow publishing a session's node branches,
//! against the fake GitLab of [`super::node_gitlab_publish`]: its text, what
//! yes and no do, and that a run after a restart opens only the merge
//! request that is missing.

use std::sync::Arc;

use testty::assertion;
use testty::region::Region;

use super::execution_graph::seed_orchestrated_session;
use super::fixture::E2eResult;
use super::node_base_merged::node;
use super::node_gitlab_publish::{
    FakeForge, Start, allow_publishing_to_gitlab, install_fake_glab, route_origin_to_forge,
    seed_unpublished_nodes,
};
use crate::common::{self, FeatureTest};

/// The creation log of `forge`, empty when `glab` never created anything.
fn creations(forge: &FakeForge) -> String {
    std::fs::read_to_string(forge.create_log()).unwrap_or_default()
}

/// Opening the session asks once. Yes pushes both finished nodes' branches
/// and opens a draft merge request for each, and the chat says publishing is
/// on.
#[tokio::test]
async fn yes_publishes_both_nodes_as_draft_merge_requests() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    let checked = Arc::clone(&forge);
    FeatureTest::new("node_publish_consent_yes")
        .with_git()
        .with_terminal_size(180, 40)
        .setup(move |env| {
            Box::pin(async move { seed_unpublished_nodes(env, &seeded, Start::Undecided).await })
        })
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("Publish node branches to GitLab?", 15000)
                    .capture_labeled("question", "The question names the remote and the identity")
                    .press_key("y")
                    .wait_for_text("Opened draft !1 for node", 30000)
                    .wait_for_text("Opened draft !2 for node", 30000)
                    .capture_labeled("opened", "The chat says both merge requests were opened")
            },
            move |_, report| {
                Box::pin(async move {
                    // Assert
                    let question = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(question.cols(), question.rows());
                    for expected in [
                        "Publish this session's node branches to `origin` at",
                        "https://gitlab.com/group/project?",
                        "Test <test@test.com>",
                        "draft merge request",
                        "`glab`",
                        "y Yes",
                        "n No",
                    ] {
                        assertion::assert_text_in_region(&question, expected, &full);
                    }
                    let opened = common::frame_from_capture(&report.captures[1]);
                    let full = Region::full(opened.cols(), opened.rows());
                    for expected in [
                        "Publishing node branches to origin at https://gitlab.com/group/project \
                         is on",
                        "https://gitlab.com/group/project/-/merge_requests/1",
                        "https://gitlab.com/group/project/-/merge_requests/2",
                    ] {
                        assertion::assert_text_in_region(&opened, expected, &full);
                    }
                    for node_id in ["api", "ui"] {
                        assert!(
                            checked.tip(&node(node_id).branch()).is_ok(),
                            "the forge holds the branch of node {node_id}"
                        );
                    }
                    assert_eq!(creations(&checked).matches("mr create ").count(), 2);
                })
            },
        )
        .await?;

    Ok(())
}

/// No pushes nothing and opens nothing: the chat says publishing is off, the
/// forge holds no node branch, and `glab` created nothing.
#[tokio::test]
async fn no_pushes_nothing_and_says_publishing_is_off() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    let checked = Arc::clone(&forge);
    FeatureTest::new("node_publish_consent_no")
        .with_git()
        .with_terminal_size(180, 40)
        .setup(move |env| {
            Box::pin(async move { seed_unpublished_nodes(env, &seeded, Start::Undecided).await })
        })
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("Publish node branches to GitLab?", 15000)
                    .press_key("n")
                    .wait_for_text("Publishing is off for this session's node branches", 15000)
                    .sleep_ms(3000)
                    .capture_labeled("off", "The chat says publishing is off")
            },
            move |_, report| {
                Box::pin(async move {
                    // Assert
                    let off = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(off.cols(), off.rows());
                    assertion::assert_text_in_region(
                        &off,
                        "Press P in the graph view to turn it on",
                        &full,
                    );
                    for node_id in ["api", "ui"] {
                        assert!(
                            checked.tip(&node(node_id).branch()).is_err(),
                            "the forge holds no branch of node {node_id}"
                        );
                    }
                    assert_eq!(creations(&checked), "");
                })
            },
        )
        .await?;

    Ok(())
}

/// A run after a restart, whose earlier run opened the merge request of `api`
/// without recording it, adopts that one and opens only the one of `ui`.
#[tokio::test]
async fn a_restart_opens_exactly_the_one_merge_request_that_is_missing() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    let checked = Arc::clone(&forge);
    FeatureTest::new("node_publish_consent_restart")
        .with_git()
        .with_terminal_size(180, 40)
        .setup(move |env| {
            Box::pin(async move {
                seed_unpublished_nodes(env, &seeded, Start::OpenedBeforeRestart).await
            })
        })
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .wait_for_text("Opened draft !2 for node \"ui\"", 30000)
                    .capture_labeled(
                        "restarted",
                        "The chat found the first and opened the second",
                    )
            },
            move |_, _| {
                Box::pin(async move {
                    // Assert
                    let created = creations(&checked);
                    assert_eq!(created.matches("mr create ").count(), 1, "{created}");
                    assert!(created.contains(&node("ui").branch()), "{created}");
                })
            },
        )
        .await?;

    Ok(())
}

/// "Also write the changelog" in a session that orchestrates its graphs and
/// may publish: the chat starts a graph whose writer works in a worktree of
/// its own, and its branch ends as a draft merge request on the forge.
#[tokio::test]
async fn an_also_do_request_of_the_orchestrator_ends_in_a_draft_merge_request() -> E2eResult {
    // Arrange
    let forge = FakeForge::new()?;
    let seeded = Arc::clone(&forge);
    let checked = Arc::clone(&forge);
    FeatureTest::new("orchestrated_writer_opens_a_draft")
        .with_git()
        .with_terminal_size(180, 40)
        .setup(move |env| {
            Box::pin(async move {
                seed_orchestrated_session(env, false, "finishes").await?;
                route_origin_to_forge(env, &seeded)?;
                allow_publishing_to_gitlab(env).await?;
                install_fake_glab(env, &seeded)
            })
        })
        .run(
            |scenario| {
                // Act
                scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Graph controls", 5000)
                    .compose(&common::open_selected_session_view())
                    .press_key("Enter")
                    .write_text("Also write the changelog")
                    .press_key("Enter")
                    .wait_for_text("Opened draft !1 for node \"changelog\"", 60000)
                    .capture_labeled("opened", "The writer's branch ended in a draft")
            },
            move |_, report| {
                Box::pin(async move {
                    // Assert
                    let opened = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(opened.cols(), opened.rows());
                    assertion::assert_text_in_region(
                        &opened,
                        "https://gitlab.com/group/project/-/merge_requests/1",
                        &full,
                    );
                    let created = creations(&checked);
                    assert_eq!(created.matches("mr create ").count(), 1, "{created}");
                    assert!(created.contains("--draft"), "{created}");
                })
            },
        )
        .await?;

    Ok(())
}
