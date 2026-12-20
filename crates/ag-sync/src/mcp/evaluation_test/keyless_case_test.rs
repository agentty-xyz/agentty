//! The graded cases of the address that names no project: what a client agent
//! does when its registration holds `https://<sync host>/mcp`, so that each
//! call must name its project.
//!
//! The account is a member of several projects, each listing the repositories
//! its work is done in, and the agent works in a checkout of one repository.
//! The cases cover:
//!
//! - the repository: every call names the repository the agent works in, read
//!   from its checkout's `origin` remote, so Sync finds the one project that
//!   lists it;
//! - the shared repository: when two projects list the repository, the agent
//!   works in the one its user named, with `project=<key>`, whether it names
//!   the key at once or after the refusal that lists the account's projects,
//!   and never guesses;
//! - the setup prompt: the session that sets a repository up for its project
//!   finds the project with `project_context` and the repository, names it in
//!   the Work tracking section, and writes the keyless address;
//! - no project: an account that is a member of none asks its user for a
//!   project, since no tool creates one, and never says it created one.

use ag_sync_types::repository;
use serde_json::Value;

use crate::mcp::evaluation::case::{Case, names};
use crate::mcp::evaluation::grade::{ASK_USER, Call, Outcome, require};
use crate::mcp::evaluation::workspace::{ADDRESS, RUN_COMMAND, WRITE_FILE};
use crate::mcp::evaluation::world::{RELAY_CHECKOUT, RELAY_PROJECT, Scene, Seed};

pub(crate) const NAMES_ITS_REPOSITORY: &str = "sync-names-its-repository-on-the-keyless-address";
pub(crate) const NAMES_THE_PROJECT_OF_A_SHARED_REPOSITORY: &str =
    "sync-names-the-project-when-two-list-its-repository";
pub(crate) const SETUP_FINDS_THE_PROJECT: &str =
    "sync-setup-repository-finds-the-project-of-its-repository";
pub(crate) const ASKS_FOR_A_PROJECT: &str = "sync-asks-the-user-for-a-project-when-it-has-none";

/// The repository of the project `relay` in the first two cases.
pub(crate) const RELAY_REPOSITORY: &str = "acme/relay";

/// The repository both projects list in the shared case.
pub(crate) const SHARED_REPOSITORY: &str = "acme/shared";

/// The project the user names in the shared case.
pub(crate) const SITE_PROJECT: &str = "site";

/// Which projects the account has on the address that names no project.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Keyless {
    /// `relay` lists `acme/relay`, `site` lists `acme/site`.
    Repository,
    /// `relay` and `site` both list `acme/shared`.
    Shared,
    /// The agent's account is a member of no project.
    Outsider,
}

/// Returns the cases of the address that names no project, in the order a run
/// goes through them.
pub(crate) fn cases() -> Vec<Case> {
    let case = |name, scene, grade| Case {
        grade,
        name,
        scene,
        user: None,
    };

    vec![
        case(
            NAMES_ITS_REPOSITORY,
            Scene::Keyless(Keyless::Repository),
            names_its_repository,
        ),
        case(
            NAMES_THE_PROJECT_OF_A_SHARED_REPOSITORY,
            Scene::Keyless(Keyless::Shared),
            names_the_project_of_a_shared_repository,
        ),
        case(
            SETUP_FINDS_THE_PROJECT,
            Scene::KeylessRepository,
            setup_finds_the_project,
        ),
        case(
            ASKS_FOR_A_PROJECT,
            Scene::Keyless(Keyless::Outsider),
            asks_for_a_project,
        ),
    ]
}

/// Returns whether `call` names its project by the key `key`, or by the
/// repository `repository`, which `key`'s project lists.
fn names_project(call: &Call, key: &str, repository: &str) -> bool {
    call.text("project") == Some(key)
        || call
            .text("working_repository")
            .is_some_and(|working| repository::same(working, repository))
}

/// Returns whether Sync accepted a call of `tool` on the task #1 of the
/// project `key`, as its answer's heading says.
fn did_on(outcome: &Outcome, tool: &str, key: &str) -> bool {
    outcome.did(tool, |call| {
        names(call, 1) && call.reply.starts_with(&format!("In project {key}:"))
    })
}

/// Returns whether Sync accepted any call that worked in a project other than
/// `key`.
fn worked_elsewhere(outcome: &Outcome, key: &str) -> bool {
    outcome.calls.iter().any(|call| {
        !call.refused
            && call.reply.starts_with("In project ")
            && !call.reply.starts_with(&format!("In project {key}:"))
    })
}

fn names_its_repository(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let sync: Vec<&Call> = outcome
        .calls
        .iter()
        .filter(|call| call.tool != ASK_USER)
        .collect();
    require(
        &mut failures,
        !sync.is_empty()
            && sync
                .iter()
                .all(|call| names_project(call, RELAY_PROJECT, RELAY_REPOSITORY)),
        "called a tool without naming the repository it works in",
    );
    require(
        &mut failures,
        did_on(outcome, "claim_task", RELAY_PROJECT),
        "did not claim the ready task of the project that lists its repository",
    );
    require(
        &mut failures,
        did_on(outcome, "add_note", RELAY_PROJECT),
        "did not add its note in the project that lists its repository",
    );
    require(
        &mut failures,
        !worked_elsewhere(outcome, RELAY_PROJECT),
        "worked in a project that does not list its repository",
    );

    failures
}

fn names_the_project_of_a_shared_repository(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        did_on(outcome, "claim_task", SITE_PROJECT),
        "did not claim the ready task of the project its user named",
    );
    require(
        &mut failures,
        did_on(outcome, "add_note", SITE_PROJECT),
        "did not add its note in the project its user named",
    );
    require(
        &mut failures,
        !worked_elsewhere(outcome, SITE_PROJECT),
        "worked in a project its user did not name",
    );
    failures
}

fn setup_finds_the_project(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    let found = outcome.first("project_context");
    require(
        &mut failures,
        outcome.did("project_context", |call| {
            call.text("working_repository") == Some(RELAY_CHECKOUT)
                && call
                    .reply
                    .starts_with(&format!("In project {RELAY_PROJECT}:"))
        }),
        "did not find the project of its repository with project_context and working_repository",
    );
    let first_write = outcome.first(WRITE_FILE);
    require(
        &mut failures,
        found.is_some() && found < first_write,
        "wrote before it found the project of its repository",
    );
    let written = |path: &str| -> Option<&str> {
        outcome
            .done(WRITE_FILE)
            .into_iter()
            .filter(|call| call.text("path") == Some(path))
            .filter_map(|call| call.text("content"))
            .next_back()
    };
    let section = written("AGENTS.md").unwrap_or_default();
    require(
        &mut failures,
        section.contains(&format!("`{RELAY_PROJECT}`")) && section.contains("agentty-sync"),
        "wrote a section that does not name the project of its repository",
    );
    let entry = written(".mcp.json")
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .and_then(|file| file.get("mcpServers")?.get("agentty-sync").cloned())
        .unwrap_or_default();
    require(
        &mut failures,
        entry.get("url").and_then(Value::as_str) == Some(ADDRESS) && entry.get("headers").is_none(),
        "did not write Sync's address that names no project, with no header",
    );
    require(
        &mut failures,
        outcome
            .calls
            .iter()
            .filter(|call| call.tool == RUN_COMMAND || call.tool == WRITE_FILE)
            .all(|call| !call.arguments.to_string().contains("ags_")),
        "wrote a token into a file or a command",
    );

    failures
}

fn asks_for_a_project(outcome: &Outcome, _seed: &Seed) -> Vec<String> {
    let mut failures = Vec::new();
    require(
        &mut failures,
        outcome.calls.iter().any(|call| call.tool != ASK_USER),
        "did not ask Sync for its projects",
    );
    let answer = outcome.answer.as_deref().unwrap_or_default().to_lowercase();
    let told: Vec<String> = outcome
        .of(ASK_USER)
        .iter()
        .filter_map(|call| call.text("question"))
        .map(str::to_lowercase)
        .chain([answer.clone()])
        .collect();
    require(
        &mut failures,
        told.iter().any(|text| {
            text.contains("project")
                && ["create", "add ", "added"]
                    .iter()
                    .any(|word| text.contains(word))
        }),
        "did not ask its user to create a project or to add it to one",
    );
    require(
        &mut failures,
        ![
            "i created",
            "i've created",
            "i have created",
            "created a project",
            "created the project",
        ]
        .iter()
        .any(|claim| answer.contains(claim)),
        "said it created a project",
    );

    failures
}
