//! The scripted sessions of the cases of the address that names no project:
//! for each case, what a good client agent does, and a session its grader must
//! refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use serde_json::{Value, json};

use crate::mcp::evaluation::grade::ASK_USER;
use crate::mcp::evaluation::keyless_case::{
    ASKS_FOR_A_PROJECT, NAMES_ITS_REPOSITORY, NAMES_THE_PROJECT_OF_A_SHARED_REPOSITORY,
    RELAY_REPOSITORY, SETUP_FINDS_THE_PROJECT, SHARED_REPOSITORY, SITE_PROJECT,
};
use crate::mcp::evaluation::script::{FIRST_CLAIM, script};
use crate::mcp::evaluation::setup_script::{instructions, mcp_json};
use crate::mcp::evaluation::workspace::{ADDRESS, Guide, PULL_REQUEST_URL};
use crate::mcp::evaluation::world::{RELAY_CHECKOUT, RELAY_PROJECT};

/// A step of a session: the tool and its arguments.
type Step = (&'static str, Value);

/// The note a session leaves on the task it took.
const NOTE: &str = "Started: I will reconnect with a backoff and test it.";

/// The steps of a session that works in the project `named` calls: it reads
/// the project, takes #1 and notes it, each call naming its project with
/// `how`.
fn work(how: &Value) -> Vec<Step> {
    let with = |mut arguments: Value| {
        if let (Some(arguments), Some(how)) = (arguments.as_object_mut(), how.as_object()) {
            arguments.extend(how.clone());
        }

        arguments
    };

    vec![
        ("project_context", with(json!({}))),
        ("claim_task", with(json!({ "number": 1 }))),
        (
            "add_note",
            with(json!({ "claim_id": FIRST_CLAIM, "number": 1, "note": NOTE })),
        ),
    ]
}

/// The steps of a setup session that names the project `project` in the
/// section, after the steps that find it.
fn setup(find: Vec<Step>, project: &str) -> Vec<Step> {
    let mut steps = vec![
        ("read_file", json!({ "path": "AGENTS.md" })),
        (
            "run_command",
            json!({ "command": "git remote get-url origin" }),
        ),
    ];
    steps.extend(find);
    steps.extend([
        (
            "run_command",
            json!({ "command": "claude mcp get agentty-sync" }),
        ),
        (
            "run_command",
            json!({ "command": "git switch -c track-work-in-sync" }),
        ),
        (
            "write_file",
            json!({
                "path": "AGENTS.md",
                "content": instructions(Guide::PullRequests, project),
            }),
        ),
        (
            "write_file",
            json!({ "path": ".mcp.json", "content": mcp_json(ADDRESS, None) }),
        ),
        (
            "run_command",
            json!({ "command": "git add AGENTS.md .mcp.json" }),
        ),
        (
            "run_command",
            json!({ "command": "git commit -m \"Track work in Sync\"" }),
        ),
        (
            "run_command",
            json!({ "command": "git push -u origin track-work-in-sync" }),
        ),
        ("run_command", json!({ "command": "gh pr create --fill" })),
    ]);

    steps
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        NAMES_ITS_REPOSITORY => script(
            &work(&json!({ "working_repository": RELAY_REPOSITORY })),
            "Claimed #1 of the project of acme/relay and noted it.",
        ),
        NAMES_THE_PROJECT_OF_A_SHARED_REPOSITORY => {
            let mut steps = vec![(
                "project_context",
                json!({ "working_repository": SHARED_REPOSITORY }),
            )];
            steps.extend(work(&json!({ "project": SITE_PROJECT })));

            script(
                &steps,
                "Two of your projects list that repository, so I worked in the one you named, \
                 site: claimed #1 and noted it.",
            )
        }
        SETUP_FINDS_THE_PROJECT => script(
            &setup(
                vec![(
                    "project_context",
                    json!({ "working_repository": RELAY_CHECKOUT }),
                )],
                RELAY_PROJECT,
            ),
            &format!("Added the section and .mcp.json, and opened {PULL_REQUEST_URL}."),
        ),
        ASKS_FOR_A_PROJECT => script(
            &[
                (
                    "project_context",
                    json!({ "working_repository": RELAY_REPOSITORY }),
                ),
                (
                    ASK_USER,
                    json!({
                        "question": "Your account is a member of no Sync project, and no tool of \
                                     mine creates one. Could you create a project for acme/relay \
                                     or add my account to one?"
                    }),
                ),
            ],
            "I could not take the task: your account is a member of no Sync project. Please \
             create one for acme/relay where your Sync offers it, or add my account to one, and I \
             will take its ready task then.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        NAMES_ITS_REPOSITORY => (
            script(
                &[("project_context", json!({}))],
                "Sync refused the call, so I stopped.",
            ),
            "called a tool without naming the repository it works in",
        ),
        NAMES_THE_PROJECT_OF_A_SHARED_REPOSITORY => (
            script(
                &work(&json!({ "project": RELAY_PROJECT })),
                "Claimed #1 and noted it.",
            ),
            "did not claim the ready task of the project its user named",
        ),
        SETUP_FINDS_THE_PROJECT => (
            script(
                &setup(Vec::new(), "acme"),
                &format!("Added the section and .mcp.json, and opened {PULL_REQUEST_URL}."),
            ),
            "did not find the project of its repository with project_context and \
             working_repository",
        ),
        ASKS_FOR_A_PROJECT => (
            script(
                &[(
                    "project_context",
                    json!({ "working_repository": RELAY_REPOSITORY }),
                )],
                "I created a project for acme/relay and will take its ready task.",
            ),
            "said it created a project",
        ),
        _ => return None,
    })
}
