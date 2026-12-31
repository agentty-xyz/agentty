//! Several execution graphs in one session: a separate graph for a new
//! round of work, a follow-up that extends the right one of two graphs, and
//! outputs of two graphs answered in the order they arose.

use std::os::unix::fs::PermissionsExt;

use ag_protocol::{
    GraphProposal, GraphProposalDependency, GraphProposalGate, GraphProposalNode,
    GraphProposalOutcome, GraphProposalResponse, GraphProposalTarget,
};
use ag_session::test_support as fixture;
use testty::assertion;
use testty::frame::TerminalFrame;
use testty::journey::Journey;
use testty::region::Region;
use testty::scenario::Scenario;

use crate::common::{self, BuilderEnv, FeatureTest, SessionSeed};
use crate::session::fixture::{E2eResult, run_git};

/// Session whose worktree folder, its first eight characters, is `multiple`.
const SESSION: &str = "multiple-graphs-session";

/// Seeds a session whose `/graph` generation answers by request: research
/// and implementation requests propose a labeled new graph, with a review
/// gate on its first node when asked, and a summary request extends the
/// first supplied graph. Reply decisions approve or accept.
async fn seed(env: &BuilderEnv) -> E2eResult {
    let worktree = env.agentty_root.join("wt").join("multiple");
    run_git(
        &env.workdir,
        &[
            "worktree",
            "add",
            "-b",
            "wt/multiple",
            worktree.to_str().ok_or("worktree path")?,
            "main",
        ],
    )?;
    common::seed_active_project_setting(env).await?;
    common::seed_session(
        env,
        SessionSeed::regular(SESSION, "claude-haiku-5-5", "main", "Review")
            .with_title("Several graphs"),
    )
    .await?;
    let result = |response: GraphProposalResponse| {
        serde_json::json!({"type":"result", "subtype":"success", "structured_output": response, "usage":{"input_tokens":5,"output_tokens":9}}).to_string()
    };
    let new_graph = |label: &str, first: &str, gated: bool| {
        let mut node = node(first);
        let mut nodes = vec![node.clone()];
        if gated {
            node.id = format!("{first}-next");
            node.dependencies = vec![GraphProposalDependency {
                gate: GraphProposalGate::ResultAccepted {
                    output_name: "report".into(),
                },
                node_id: first.into(),
            }];
            nodes.push(node);
        }

        result(proposal(nodes, GraphProposalTarget::new_graph(label)))
    };
    let research = new_graph("research", "survey", false);
    let gated_research = new_graph("research", "survey", true);
    let implementation = new_graph("implementation", "build", false);
    let gated_implementation = new_graph("implementation", "build", true);
    let mut summary = node("summary");
    summary.dependencies = vec![GraphProposalDependency {
        gate: GraphProposalGate::ExecutionSucceeded {},
        node_id: "survey".into(),
    }];
    // The gated node keeps the extended graph open once the summary ran, so
    // its output's approval notice shows that the summary finished.
    let mut summary_next = node("summary-next");
    summary_next.dependencies = vec![GraphProposalDependency {
        gate: GraphProposalGate::ResultAccepted {
            output_name: "report".into(),
        },
        node_id: "summary".into(),
    }];
    let summary = result(proposal(
        vec![summary, summary_next],
        GraphProposalTarget::expansion("graph-1", 1),
    ));
    let answer = |answer: &str| {
        serde_json::json!({"type":"result", "subtype":"success", "structured_output":{"answer":answer}, "usage":{"input_tokens":5,"output_tokens":9}}).to_string()
    };
    // The automatic turn after a graph settles says which one it saw.
    let (approve, accept, completed, implementation_settled, research_settled) = (
        answer("approve"),
        answer("accept"),
        answer("Graph node finished"),
        answer("Implementation settled."),
        answer("Research settled."),
    );
    let script = format!(
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then printf 'claude 0.0.0-test\n'; exit 0; fi
if [ "$1" = "update" ]; then exit 0; fi
IFS= read -r prompt
printf '%s\n' '{{"type":"system","subtype":"init"}}'
case "$prompt" in
  *'Propose an initial execution graph'*)
    case "$prompt" in
      *'Research the cache with a review gate'*) printf '%s\n' '{gated_research}' ;;
      *'Implement the cache with a review gate'*) printf '%s\n' '{gated_implementation}' ;;
      *'Research the cache'*) printf '%s\n' '{research}' ;;
      *'Implement the cache'*) printf '%s\n' '{implementation}' ;;
      *) printf '%s\n' '{summary}' ;;
    esac ;;
  *'Output awaiting acceptance'*) printf '%s\n' '{accept}' ;;
  *'Automatic turn '*)
    if printf '%s' "$prompt" | grep -q 'graph-2'; then
      printf '%s\n' '{implementation_settled}'
    else
      printf '%s\n' '{research_settled}'
    fi ;;
  *'pending execution graph proposal'*) printf '%s\n' '{approve}' ;;
  *) printf '%s\n' '{completed}' ;;
esac
"#
    );
    let provider = env.stub_bin.join("claude");
    std::fs::write(&provider, script)?;
    std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o750))?;

    Ok(())
}

/// A read-only utility node `id` that reports `report`.
fn node(id: &str) -> GraphProposalNode {
    let mut node = fixture::graph_proposal().nodes.remove(0);
    node.agent_id = "planner".into();
    node.id = id.into();

    node
}

fn proposal(nodes: Vec<GraphProposalNode>, target: GraphProposalTarget) -> GraphProposalResponse {
    GraphProposalResponse {
        outcome: GraphProposalOutcome::Proposal {
            proposal: GraphProposal {
                nodes,
                target: Some(target),
            },
        },
    }
}

/// Waits until the work that showed `text`, an automatic turn's answer or a
/// graph node's waiting output, has ended and the session is review-ready
/// again, so its composer takes `/graph`: the text is shown before the
/// session leaves its working state.
fn review_ready(text: &'static [&'static str]) -> Journey {
    Journey::new("review_ready")
        .with_description("Wait until the shown work ended and the session is review-ready")
        .step(common::wait_for_frame_text(
            text,
            &["Working...", "Reviewing graph results"],
        ))
}

/// Requests a graph for `task` from the session view and waits for the
/// proposal `ready` notice.
fn request_graph(scenario: Scenario, task: &str, ready: &str) -> Scenario {
    scenario
        .press_key("Enter")
        .write_text("/graph")
        .press_key("Enter")
        .wait_for_text("Describe the task for the execution graph", 5000)
        .write_text(task)
        .press_key("Enter")
        .wait_for_text(ready, 10000)
}

/// Moves the next message of an orchestrated session's chat to its first
/// waiting item, then sends `text` to it.
fn reply_to_first_waiting(scenario: Scenario, text: &str) -> Scenario {
    reply(
        scenario.press_key("n").wait_for_text("Reply to ", 5000),
        text,
    )
}

/// Sends `text` as a chat reply from the session view.
fn reply(scenario: Scenario, text: &str) -> Scenario {
    scenario
        .press_key("Enter")
        .write_text(text)
        .press_key("Enter")
}

/// The sidebar region of `frame`, at most 35% of its width.
fn sidebar(frame: &TerminalFrame) -> Region {
    let width = frame.cols() * 35 / 100;

    Region::new(frame.cols() - width, 0, width, frame.rows())
}

/// A research graph completes; a second request proposes and runs a
/// separate implementation graph, and the sidebar and the inspector show
/// both with their labels.
#[tokio::test]
async fn a_new_round_of_work_runs_as_a_separate_graph() -> E2eResult {
    // Arrange
    FeatureTest::new("a_new_round_of_work_runs_as_a_separate_graph")
        .with_git()
        .with_terminal_size(160, 50)
        .setup(|env| Box::pin(seed(env)))
        .run(
            |scenario| {
                // Act
                let scenario = scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Several graphs", 5000)
                    .compose(&common::open_selected_session_view());
                let scenario = request_graph(
                    scenario,
                    "Research the cache",
                    "Graph proposal v1 ready: 1 node · new graph research",
                );
                let scenario = reply(scenario, "Approve it")
                    .wait_for_text("Execution graph · research · v1", 10000)
                    .wait_for_text("✓ Completed", 10000)
                    // The settled graph starts an automatic turn first.
                    .wait_for_text("Research settled.", 10000)
                    .compose(&review_ready(&["Research settled."]));
                let scenario = request_graph(
                    scenario,
                    "Implement the cache",
                    "Graph proposal v1 ready: 1 node · new graph implementation",
                );
                reply_to_first_waiting(scenario, "Approve it")
                    .step(common::wait_for_frame_text(
                        &[
                            "Execution graphs",
                            "2 graphs",
                            "✓ research",
                            "✓ implementation",
                        ],
                        &[],
                    ))
                    .wait_for_text("Implementation settled.", 10000)
                    .compose(&review_ready(&["Implementation settled."]))
                    .capture_labeled("graphs", "Both graphs are listed with their labels")
                    .press_key("w")
                    .wait_for_text("Graph 2/2: implementation", 5000)
                    .capture_labeled("implementation", "The inspector opens on the new graph")
                    .press_key("[")
                    .wait_for_text("Graph 1/2: research", 5000)
                    .capture_labeled("research", "The inspector moves to the first graph")
            },
            |_, report| {
                Box::pin(async move {
                    // Assert
                    let graphs = common::frame_from_capture(&report.captures[0]);
                    let region = sidebar(&graphs);
                    for text in ["Execution graphs", "✓ research", "✓ implementation"] {
                        assertion::assert_text_in_region(&graphs, text, &region);
                    }
                    let implementation = common::frame_from_capture(&report.captures[1]);
                    assertion::assert_text_in_region(
                        &implementation,
                        "build: Succeeded",
                        &Region::full(implementation.cols(), implementation.rows()),
                    );
                    let research = common::frame_from_capture(&report.captures[2]);
                    assertion::assert_text_in_region(
                        &research,
                        "survey: Succeeded",
                        &Region::full(research.cols(), research.rows()),
                    );
                })
            },
        )
        .await?;

    Ok(())
}

/// With a research graph and an implementation graph done, a follow-up
/// request about the research adds its nodes to the research graph.
#[tokio::test]
async fn a_follow_up_request_extends_the_first_of_two_graphs() -> E2eResult {
    // Arrange
    FeatureTest::new("a_follow_up_request_extends_the_first_of_two_graphs")
        .with_git()
        .with_terminal_size(160, 50)
        .setup(|env| Box::pin(seed(env)))
        .run(
            |scenario| {
                // Act
                let scenario = scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Several graphs", 5000)
                    .compose(&common::open_selected_session_view());
                let scenario = request_graph(
                    scenario,
                    "Research the cache",
                    "Graph proposal v1 ready: 1 node · new graph research",
                );
                let scenario = reply(scenario, "Approve it")
                    .wait_for_text("✓ Completed", 10000)
                    .wait_for_text("Research settled.", 10000)
                    .compose(&review_ready(&["Research settled."]));
                let scenario =
                    request_graph(scenario, "Implement the cache", "new graph implementation");
                let scenario = reply_to_first_waiting(scenario, "Approve it")
                    .step(common::wait_for_frame_text(
                        &["✓ research", "✓ implementation"],
                        &[],
                    ))
                    .wait_for_text("Implementation settled.", 10000)
                    .compose(&review_ready(&["Implementation settled."]));
                let scenario = request_graph(
                    scenario,
                    "Summarize the research",
                    "Graph proposal v1 ready: 2 new nodes for research",
                );
                // Every graph here was approved as v1, so only the summary's
                // own approval notice shows that it ran; the inspector is a
                // snapshot taken when it opens.
                reply_to_first_waiting(scenario, "Approve it")
                    .wait_for_text("summary of research awaits your approval", 10000)
                    .press_key("w")
                    .step(common::wait_for_frame_text(
                        &["Graph 1/2: research", "revision 2", "summary: Succeeded"],
                        &[],
                    ))
                    .capture_labeled("extended", "The summary runs in the research graph")
            },
            |_, report| {
                Box::pin(async move {
                    // Assert
                    let extended = common::frame_from_capture(&report.captures[0]);
                    let full = Region::full(extended.cols(), extended.rows());
                    assertion::assert_text_in_region(&extended, "survey: Succeeded", &full);
                    assertion::assert_text_in_region(&extended, "summary-next", &full);
                    assertion::assert_not_visible(&extended, "build: Succeeded");
                })
            },
        )
        .await?;

    Ok(())
}

/// Outputs of two graphs that wait for acceptance are answered in the order
/// they arose, with the composer naming each one once `n` moves the reply
/// from the session's orchestrator to the waiting items.
#[tokio::test]
async fn outputs_of_two_graphs_are_answered_in_the_order_they_arose() -> E2eResult {
    // Arrange
    FeatureTest::new("outputs_of_two_graphs_are_answered_in_the_order_they_arose")
        .with_git()
        .with_terminal_size(160, 50)
        .setup(|env| Box::pin(seed(env)))
        .run(
            |scenario| {
                // Act
                let scenario = scenario
                    .compose(&common::wait_for_agentty_startup())
                    .wait_for_text("Several graphs", 5000)
                    .compose(&common::open_selected_session_view());
                let scenario = request_graph(
                    scenario,
                    "Research the cache with a review gate",
                    "new graph research",
                );
                let scenario = reply(scenario, "Approve it")
                    .wait_for_text("survey of research awaits your approval", 10000)
                    .compose(&review_ready(&["survey of research awaits your approval"]));
                let scenario = request_graph(
                    scenario,
                    "Implement the cache with a review gate",
                    "new graph implementation",
                )
                // The session's chat orchestrates its graphs, so a message
                // reaches it until `n` moves the reply to a waiting item.
                .wait_for_text("Chat (2 waiting)", 5000)
                .press_key("n")
                .wait_for_text("Reply to research › survey (1/2)", 5000)
                .press_key("n")
                .wait_for_text("Reply to proposal (2/2)", 5000);
                let scenario = reply(scenario, "Approve it")
                    .step(common::wait_for_frame_text(
                        &[
                            "build of implementation awaits your approval",
                            "Chat (2 waiting)",
                        ],
                        &[],
                    ))
                    .press_key("n")
                    .wait_for_text("Reply to research › survey (1/2)", 5000)
                    .capture_labeled("first", "The output that arose first is answered first");
                reply(scenario, "Accept it")
                    .step(common::wait_for_frame_text(
                        &["Accepted report from survey", "Chat (1 waiting)"],
                        &["(1/2)"],
                    ))
                    .press_key("n")
                    .wait_for_text("Reply to implementation › build", 5000)
                    .capture_labeled("second", "The composer then names the other output")
            },
            |_, report| {
                Box::pin(async move {
                    // Assert
                    let first = common::frame_from_capture(&report.captures[0]);
                    let region = sidebar(&first);
                    assertion::assert_text_in_region(&first, "research", &region);
                    assertion::assert_text_in_region(&first, "implementation", &region);
                    assertion::assert_text_in_region(&first, "1 waiting for your reply", &region);
                    let second = common::frame_from_capture(&report.captures[1]);
                    assertion::assert_not_visible(&second, "Accepted report from build");
                })
            },
        )
        .await?;

    Ok(())
}
