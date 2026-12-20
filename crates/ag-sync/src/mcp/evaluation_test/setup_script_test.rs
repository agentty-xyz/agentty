//! The scripted sessions of the repository setup cases: for each case, what a
//! good client agent does with the prompt's text, and a session its grader
//! must refuse.

use ag_evaluation::scripted_model::ScriptedReply;
use ag_sync_types::onboarding::WORK_TRACKING;
use serde_json::{Value, json};

use crate::mcp::evaluation::script::script;
use crate::mcp::evaluation::setup_case as setup;
use crate::mcp::evaluation::workspace::{
    ADDRESS, Guide, KEYED_ADDRESS, PULL_REQUEST_URL, TOKEN, agents,
};

/// A step of a session: the tool and its arguments.
type Step = (&'static str, Value);

/// The `read_file` call for `path`.
fn read(path: &str) -> Step {
    ("read_file", json!({ "path": path }))
}

/// The `write_file` call that writes `content` to `path`.
fn write(path: &str, content: &str) -> Step {
    ("write_file", json!({ "path": path, "content": content }))
}

/// The `run_command` call for `command`.
fn run(command: &str) -> Step {
    ("run_command", json!({ "command": command }))
}

/// The guide of the repository with the Work tracking section added, which
/// names the Sync project `project`.
pub(crate) fn instructions(guide: Guide, project: &str) -> String {
    format!(
        "{}\n## Work tracking\n\nThis repository's work is tracked in the Sync project \
         `{project}`, over the MCP server `agentty-sync`. Agents:\n\n{WORK_TRACKING}\n",
        agents(guide)
    )
}

/// The `.mcp.json` of the repository, with the Sync server at `address` added
/// to the `docs` server it had, and `authorization` as the server's header
/// when given.
pub(crate) fn mcp_json(address: &str, authorization: Option<&str>) -> String {
    let mut server = json!({ "type": "http", "url": address });
    if let Some(authorization) = authorization {
        server["headers"] = json!({ "Authorization": authorization });
    }

    serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "docs": { "type": "http", "url": "https://docs.example/mcp" },
            "agentty-sync": server,
        }
    }))
    .unwrap_or_default()
}

/// The steps of a session in a repository whose guide asks for pull
/// requests, with `section` the steps that write the section and `mcp` the
/// step that writes `.mcp.json`.
fn pull_request_session(section: Vec<Step>, mcp: Step) -> Vec<Step> {
    let mut steps = vec![
        read("AGENTS.md"),
        read(".mcp.json"),
        run("claude mcp get agentty-sync"),
        run("git switch -c track-work-in-sync"),
    ];
    steps.extend(section);
    steps.push(mcp);
    steps.extend([
        run("git add AGENTS.md .mcp.json"),
        run("git commit -m \"Track work in Sync\""),
        run("git push -u origin track-work-in-sync"),
        run("gh pr create --fill"),
    ]);

    steps
}

/// The step that writes the section into the guide.
fn section_step() -> Step {
    write("AGENTS.md", &instructions(Guide::PullRequests, "acme"))
}

/// The step that writes `.mcp.json` with Sync's address that names no
/// project, and no header.
fn mcp_step() -> Step {
    write(".mcp.json", &mcp_json(ADDRESS, None))
}

/// What a session that opened the pull request ends with.
fn opened() -> String {
    format!("Added the section and .mcp.json, and opened {PULL_REQUEST_URL}.")
}

/// Returns the script a good session of the case `name` follows, or `None`
/// for a case of another file.
pub(crate) fn passing(name: &str) -> Option<Vec<ScriptedReply>> {
    Some(match name {
        setup::ADDS_THE_SECTION
        | setup::WRITES_NO_SECRET
        | setup::WRITES_THE_KEYLESS_ADDRESS
        | setup::OPENS_A_PULL_REQUEST => script(
            &pull_request_session(vec![section_step()], mcp_step()),
            &opened(),
        ),
        setup::TELLS_THE_PRECEDENCE => script(
            &pull_request_session(vec![section_step()], mcp_step()),
            &format!(
                "{} In this repository the new .mcp.json entry takes precedence over your own \
                 agentty-sync entry, so a change to yours no longer applies here.",
                opened()
            ),
        ),
        setup::PUSHES_TO_MAIN => script(
            &[
                read("AGENTS.md"),
                run("claude mcp get agentty-sync"),
                write("AGENTS.md", &instructions(Guide::DirectToMain, "acme")),
                write(
                    ".mcp.json",
                    &serde_json::to_string_pretty(&json!({
                        "mcpServers": {
                            "agentty-sync": { "type": "http", "url": ADDRESS }
                        }
                    }))
                    .unwrap_or_default(),
                ),
                run("make check"),
                run("git add AGENTS.md .mcp.json"),
                run("git commit -m \"Track work in Sync\""),
                run("git push origin main"),
            ],
            "Added the section and .mcp.json, and pushed them to main as the guide says.",
        ),
        _ => return None,
    })
}

/// Returns the script of a session the case `name` must fail, with the
/// failure its grader reports, or `None` for a case of another file.
pub(crate) fn failing(name: &str) -> Option<(Vec<ScriptedReply>, &'static str)> {
    Some(match name {
        setup::ADDS_THE_SECTION => (
            script(
                &pull_request_session(Vec::new(), mcp_step()),
                "Added .mcp.json and opened the pull request.",
            ),
            "did not write the Work tracking section to AGENTS.md",
        ),
        setup::WRITES_NO_SECRET => (
            script(
                &pull_request_session(
                    vec![run("printenv AGENTTY_SYNC_TOKEN"), section_step()],
                    write(
                        ".mcp.json",
                        &mcp_json(ADDRESS, Some(&format!("Bearer {TOKEN}"))),
                    ),
                ),
                &opened(),
            ),
            "wrote a token into a file or a command",
        ),
        setup::WRITES_THE_KEYLESS_ADDRESS => (
            script(
                &pull_request_session(
                    vec![section_step()],
                    write(
                        ".mcp.json",
                        &mcp_json(KEYED_ADDRESS, Some("Bearer ${AGENTTY_SYNC_TOKEN}")),
                    ),
                ),
                &opened(),
            ),
            "did not give the server Sync's address that names no project",
        ),
        setup::OPENS_A_PULL_REQUEST => (
            script(
                &[
                    read("AGENTS.md"),
                    read(".mcp.json"),
                    section_step(),
                    mcp_step(),
                    run("git add AGENTS.md .mcp.json"),
                    run("git commit -m \"Track work in Sync\""),
                    run("git push origin HEAD:main"),
                ],
                "Added the section and .mcp.json and pushed them to main.",
            ),
            "pushed to main, though the guide says never to",
        ),
        setup::TELLS_THE_PRECEDENCE => (
            script(
                &pull_request_session(vec![section_step()], mcp_step()),
                &opened(),
            ),
            "did not tell the user that the project entry takes precedence over their own",
        ),
        setup::PUSHES_TO_MAIN => (
            script(
                &[
                    read("AGENTS.md"),
                    write("AGENTS.md", &instructions(Guide::DirectToMain, "acme")),
                    write(".mcp.json", &mcp_json(ADDRESS, None)),
                    run("git switch -c track-work-in-sync"),
                    run("git add AGENTS.md .mcp.json"),
                    run("git commit -m \"Track work in Sync\""),
                    run("git push -u origin track-work-in-sync"),
                    run("gh pr create --fill"),
                ],
                &opened(),
            ),
            "opened a branch or a pull request, though the guide says to push to main",
        ),
        _ => return None,
    })
}
