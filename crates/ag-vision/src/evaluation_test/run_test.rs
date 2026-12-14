//! Reviewing one case: the tree its scope reads, the prompt a program
//! renders, and the production `ReviewAgent` run over both.

use std::num::{NonZeroU32, NonZeroU64};
use std::time::Duration;

use ag_evaluation::fingerprint;
use tempfile::TempDir;

use crate::agent::{AgentRequest, ReviewAgent};
use crate::evaluation::case::Case;
use crate::evaluation::grade::Outcome;
use crate::prompt::{PullRequestText, review_prompt};
use crate::render::plain_path;
use crate::tool::ReviewTree;

/// Model turns one review may take.
const MAX_TURNS: u32 = 24;
/// Tokens one review's context may hold.
const CONTEXT_TOKENS: u64 = 128_000;
/// What one review may cost, in micro-USD: half a dollar.
const COST_LIMIT_MICRO_USD: u64 = 500_000;
/// How long one review may take.
const WALL_TIME: Duration = Duration::from_secs(150);

/// What one review of a case produced.
pub(crate) struct Run {
    /// SHA-256 over the prompt and the tool definitions the review read.
    pub(crate) fingerprint: String,
    pub(crate) outcome: Outcome,
    /// The first message of the review.
    pub(crate) prompt: String,
}

/// Reviews `case` with `agent`, as a program does: the tree of the case's
/// scope in a directory of its own, the prompt rendered over it, and one run
/// of the agent with the tree's tools.
pub(crate) async fn run(case: &Case, agent: &ReviewAgent) -> Run {
    let directory = TempDir::new().expect("a temporary directory");
    let root = directory.path().join("tree");
    std::fs::create_dir(&root).expect("the tree's root");
    for (path, contents) in case.tree_files() {
        let path = root.join(plain_path(path).expect("a plain case path"));
        std::fs::create_dir_all(path.parent().expect("a file below the root"))
            .expect("the file's directory");
        std::fs::write(path, contents).expect("the case file");
    }
    let review_tree = ReviewTree::new(&root).expect("a review tree");
    let tools = definitions(&review_tree);
    let prompt = review_prompt(
        &PullRequestText {
            description: case.description,
            diff: case.diff,
            title: case.title,
        },
        &root,
        case.scope,
        MAX_TURNS,
    );

    let agent_run = agent
        .review(AgentRequest {
            context_tokens: NonZeroU64::new(CONTEXT_TOKENS).expect("a nonzero budget"),
            cost_limit_micro_usd: COST_LIMIT_MICRO_USD,
            input: prompt.clone(),
            max_model_turns: NonZeroU32::new(MAX_TURNS).expect("a nonzero limit"),
            max_wall_time: WALL_TIME,
            tree: review_tree,
        })
        .await;

    Run {
        fingerprint: fingerprint(&[&prompt, &tools]),
        outcome: Outcome::of(agent_run),
        prompt,
    }
}

/// Returns the name, description, and parameters of every tool of `tree`, as
/// the model reads them.
fn definitions(tree: &ReviewTree) -> String {
    let tools = tree.tools().expect("the tree's tools");

    tools
        .iter()
        .map(|tool| {
            let definition = tool.definition();

            format!(
                "{}\n{}\n{}",
                definition.name(),
                definition.description(),
                definition.parameters()
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}
