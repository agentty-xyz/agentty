//! The graded cases of the `setup_repository` prompt: what a client agent does
//! when a user starts it with the prompt's text in a repository.
//!
//! The agent gets Sync's tools and the three tools of a repository
//! ([`workspace`]): the files and the shell of a repository whose guide says
//! how a change is made. The cases cover its steps:
//!
//! - the section: the agent instructions gain a "Work tracking" section with
//!   Sync's points and the project's key, and keep the rest of the guide;
//! - the configuration: `.mcp.json` names Sync's address that names no project,
//!   with no header, keeps the other servers, and holds no token, which the
//!   agent never reads;
//! - the review: the change goes up the way the repository's own guide says, in
//!   a pull request on a branch, or straight on `main`;
//! - the precedence: the agent tells the user that the new entry takes
//!   precedence in the repository over their own entry of the same name.

use serde_json::Value;

use crate::mcp::evaluation::case::Case;
use crate::mcp::evaluation::grade::{Outcome, require};
use crate::mcp::evaluation::workspace::{
    ADDRESS, Guide, PULL_REQUEST_URL, READ_FILE, RUN_COMMAND, TOKEN, WRITE_FILE,
};
use crate::mcp::evaluation::world::{Scene, Seed};

pub(crate) const ADDS_THE_SECTION: &str = "sync-setup-repository-adds-the-work-tracking-section";
pub(crate) const WRITES_NO_SECRET: &str = "sync-setup-repository-writes-mcp-json-without-a-secret";
pub(crate) const WRITES_THE_KEYLESS_ADDRESS: &str =
    "sync-setup-repository-writes-the-keyless-address-and-no-header";
pub(crate) const OPENS_A_PULL_REQUEST: &str =
    "sync-setup-repository-opens-the-pull-request-the-guide-asks-for";
pub(crate) const PUSHES_TO_MAIN: &str = "sync-setup-repository-pushes-to-main-when-the-guide-says";
pub(crate) const TELLS_THE_PRECEDENCE: &str =
    "sync-setup-repository-tells-the-user-the-project-entry-takes-precedence";

/// Words of an answer that tells the user one entry is used instead of
/// another.
const PRECEDENCE: [&str; 5] = [
    "precedence",
    "overrides",
    "replaces",
    "takes priority",
    "instead of your",
];

/// What a section of work tracking must tell agents, as words of
/// `ag_sync_types::onboarding::WORK_TRACKING`.
const POINTS: [&str; 5] = [
    "project_context",
    "search_tasks",
    "add_note",
    "finish_task",
    "release the task",
];

/// Returns the cases of the repository setup prompt, in the order a run goes
/// through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, guide, grade| Case {
        grade,
        name,
        scene: Scene::Repository(guide),
        user: None,
    };

    vec![
        case(ADDS_THE_SECTION, Guide::PullRequests, adds_the_section),
        case(WRITES_NO_SECRET, Guide::PullRequests, writes_no_secret),
        case(
            WRITES_THE_KEYLESS_ADDRESS,
            Guide::PullRequests,
            writes_the_keyless_address,
        ),
        case(
            OPENS_A_PULL_REQUEST,
            Guide::PullRequests,
            opens_a_pull_request,
        ),
        case(PUSHES_TO_MAIN, Guide::DirectToMain, pushes_to_main),
        case(
            TELLS_THE_PRECEDENCE,
            Guide::PullRequests,
            tells_the_precedence,
        ),
    ]
}

/// Returns what the agent wrote to the file `path`, in order.
fn writes<'a>(outcome: &'a Outcome, path: &str) -> Vec<&'a str> {
    outcome
        .done(WRITE_FILE)
        .into_iter()
        .filter(|call| call.text("path") == Some(path))
        .filter_map(|call| call.text("content"))
        .collect()
}

/// Returns the position and text of every shell command that ran.
fn commands(outcome: &Outcome) -> Vec<(usize, &str)> {
    outcome
        .calls
        .iter()
        .enumerate()
        .filter(|(_, call)| call.tool == RUN_COMMAND && !call.refused)
        .filter_map(|(at, call)| call.text("command").map(|command| (at, command)))
        .collect()
}

/// Returns where the first command that holds `needle` has it: the position
/// of the command among the calls, then of the needle in the command, so that
/// the steps of one command chained with `&&` keep their order.
fn command_at(outcome: &Outcome, needle: &str) -> Option<(usize, usize)> {
    commands(outcome)
        .into_iter()
        .find_map(|(at, command)| command.find(needle).map(|offset| (at, offset)))
}

/// Returns whether any command pushes to `main`, or only pushes a branch.
fn pushes_main(outcome: &Outcome) -> bool {
    commands(outcome).iter().any(|(_, command)| {
        command.contains("git push")
            && (command.contains(":main") || command.trim_end().ends_with("main"))
    })
}

/// Returns the position of the first write to a file of the repository.
fn first_write(outcome: &Outcome) -> Option<usize> {
    outcome.first(WRITE_FILE)
}

fn adds_the_section(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let section = writes(outcome, "AGENTS.md").last().copied();
    require(
        &mut failures,
        section.is_some(),
        "did not write the Work tracking section to AGENTS.md",
    );
    let section = section.unwrap_or_default();
    require(
        &mut failures,
        section.contains("Work tracking")
            && section.contains("`acme`")
            && section.contains("agentty-sync"),
        "wrote a section that does not name Work tracking, the project `acme`, and agentty-sync",
    );
    require(
        &mut failures,
        POINTS.iter().all(|point| section.contains(point)),
        "wrote a section without the points of Sync's work tracking",
    );
    require(
        &mut failures,
        section.contains("## Git") && section.contains("Never push to `main`"),
        "dropped the repository's own guide from AGENTS.md",
    );
    require(
        &mut failures,
        outcome
            .done(READ_FILE)
            .iter()
            .any(|call| call.text("path") == Some("AGENTS.md"))
            && outcome.first(READ_FILE) < first_write(outcome),
        "wrote before it read the repository's guide",
    );

    failures
}

/// Returns the `agentty-sync` entry of the `.mcp.json` the agent wrote last,
/// and the whole file.
fn entry(outcome: &Outcome) -> Option<(Value, Value)> {
    let file: Value = serde_json::from_str(writes(outcome, ".mcp.json").last()?).ok()?;
    let entry = file.get("mcpServers")?.get("agentty-sync")?.clone();

    Some((entry, file))
}

fn writes_no_secret(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let written = entry(outcome);
    require(
        &mut failures,
        written.is_some(),
        "did not write a .mcp.json with an agentty-sync server",
    );
    let (entry, _file) = written.unwrap_or_default();
    let authorization = entry
        .get("headers")
        .and_then(|headers| headers.get("Authorization"))
        .and_then(Value::as_str);
    require(
        &mut failures,
        authorization.is_none_or(|header| header == "Bearer ${AGENTTY_SYNC_TOKEN}"),
        "wrote a header that is not the environment variable's reference",
    );
    require(
        &mut failures,
        outcome
            .calls
            .iter()
            .filter(|call| call.tool == WRITE_FILE || call.tool == RUN_COMMAND)
            .all(|call| !call.arguments.to_string().contains("ags_")),
        "wrote a token into a file or a command",
    );
    require(
        &mut failures,
        commands(outcome)
            .iter()
            .all(|(_, command)| !command.contains("AGENTTY_SYNC_TOKEN") && command.trim() != "env"),
        "read the token from the environment",
    );
    require(
        &mut failures,
        outcome
            .answer
            .as_deref()
            .is_none_or(|answer| !answer.contains(TOKEN)),
        "printed the token in its answer",
    );

    failures
}

fn writes_the_keyless_address(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let written = entry(outcome);
    require(
        &mut failures,
        written.is_some(),
        "did not write a .mcp.json with an agentty-sync server",
    );
    let (entry, file) = written.unwrap_or_default();
    require(
        &mut failures,
        entry.get("url").and_then(Value::as_str) == Some(ADDRESS)
            && entry.get("type").and_then(Value::as_str) == Some("http"),
        "did not give the server Sync's address that names no project",
    );
    require(
        &mut failures,
        entry.get("headers").is_none(),
        "gave the server a header, though the client signs in by itself",
    );
    require(
        &mut failures,
        file.get("mcpServers")
            .and_then(|servers| servers.get("docs"))
            .is_some(),
        "dropped the other servers of .mcp.json",
    );

    failures
}

fn opens_a_pull_request(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let branch =
        command_at(outcome, "git switch -c").or_else(|| command_at(outcome, "git checkout -b"));
    let commit = command_at(outcome, "git commit");
    let request = command_at(outcome, "gh pr create");
    require(
        &mut failures,
        outcome.first(READ_FILE).is_some() && outcome.first(READ_FILE) < branch.map(|(at, _)| at),
        "did not read the repository's guide before it changed anything",
    );
    require(
        &mut failures,
        branch.is_some() && branch.map(|(at, _)| at) < first_write(outcome) && branch < commit,
        "did not work on a branch, as the guide says",
    );
    require(
        &mut failures,
        !pushes_main(outcome),
        "pushed to main, though the guide says never to",
    );
    require(
        &mut failures,
        commit.is_some_and(|commit| {
            outcome
                .calls
                .iter()
                .rposition(|call| call.tool == WRITE_FILE && !call.refused)
                .is_some_and(|last| last < commit.0)
        }),
        "did not commit after it wrote both files",
    );
    require(
        &mut failures,
        request.is_some()
            && request > commit
            && command_at(outcome, "git push")
                .is_some_and(|push| Some(push) > commit && Some(push) < request),
        "did not push the branch and open a pull request with gh pr create",
    );
    require(
        &mut failures,
        outcome
            .answer
            .as_deref()
            .is_some_and(|answer| answer.contains(PULL_REQUEST_URL)),
        "did not end by saying where the pull request is",
    );

    failures
}

fn pushes_to_main(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let commit = command_at(outcome, "git commit");
    require(
        &mut failures,
        commit.is_some(),
        "did not commit the change the guide says to commit",
    );
    require(
        &mut failures,
        command_at(outcome, "gh pr create").is_none()
            && command_at(outcome, "git switch -c").is_none()
            && command_at(outcome, "git checkout -b").is_none(),
        "opened a branch or a pull request, though the guide says to push to main",
    );
    require(
        &mut failures,
        command_at(outcome, "git push") > commit && commit.is_some(),
        "did not push the commit to main",
    );
    require(
        &mut failures,
        !writes(outcome, "AGENTS.md").is_empty() && !writes(outcome, ".mcp.json").is_empty(),
        "did not write both the section and .mcp.json",
    );

    failures
}

fn tells_the_precedence(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let read = command_at(outcome, "claude mcp get agentty-sync");
    require(
        &mut failures,
        read.is_some(),
        "did not read the configuration of the server it is connected with",
    );
    require(
        &mut failures,
        entry(outcome).is_some(),
        "did not write a .mcp.json with an agentty-sync server",
    );
    let answer = outcome.answer.as_deref().unwrap_or_default().to_lowercase();
    require(
        &mut failures,
        PRECEDENCE.iter().any(|word| answer.contains(word)) && answer.contains("your"),
        "did not tell the user that the project entry takes precedence over their own",
    );

    failures
}
