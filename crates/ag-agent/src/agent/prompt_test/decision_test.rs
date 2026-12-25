//! Tests of when the task context says that the agent may decide a question
//! of its task.

use ag_contracts::{McpBearerToken, ResponseStyle, SessionMcpServer, TaskContext};
use ag_protocol::TurnPrompt;

use super::support::{normalize_prompt, session_request};
use crate::agent::prompt::session_turn_prompt;

/// Renders a turn on a task whose Sync server offers `record_decision` as
/// `records_decisions` says, or has no server when it is `None`.
fn render(records_decisions: Option<bool>) -> String {
    let mut request = session_request(
        TurnPrompt::from_text("Go on.".to_string()),
        ResponseStyle::Concise,
        None,
    );
    request.task_context = Some(TaskContext {
        acceptance_criteria: Vec::new(),
        brief: "Rename the flag.".to_string(),
        depends_on: Vec::new(),
        human_input: None,
        links: Vec::new(),
        number: Some(12),
    });
    request.sync_mcp = records_decisions.map(|records_decisions| SessionMcpServer {
        bearer_token: McpBearerToken::new("loopback-secret".to_string()),
        client: None,
        name: "agentty-sync".to_string(),
        records_decisions,
        url: "http://127.0.0.1:4321/mcp".to_string(),
    });

    session_turn_prompt(&request)
        .expect("task context prompt should render")
        .text
}

#[test]
fn the_task_context_says_what_the_agent_may_decide() {
    // Arrange, Act
    let prompt = render(Some(true));

    // Assert
    let (rules, _) = prompt
        .split_once("\n<task-context>\n")
        .expect("context block should open");
    let rules = normalize_prompt(rules);
    assert!(rules.contains("call Sync's `record_decision` with the options"));
    assert!(rules.contains("yours only where Sync's `project_context` says that agents decide"));
    assert!(rules.contains("Send any `claim_id`: the session replaces it with its own."));
    assert!(rules.contains("`human_input` in the block below is a person's answer and settles"));
    assert!(rules.contains(
        "read the task again with Sync's `get_task` and the `number` in the block. When a person \
         changed"
    ));
    assert!(
        rules.contains(
            "Only the user confirms that, once the session ends, except on a closing check"
        )
    );
    assert!(!prompt.contains("\n\n\n"));
    assert!(!prompt.contains("{%"));
}

#[test]
fn the_task_context_names_no_decision_tool_that_the_turn_lacks() {
    // Arrange, Act
    let older_sync = render(Some(false));
    let no_server = render(None);

    // Assert
    assert_eq!(older_sync, no_server);
    assert!(!older_sync.contains("record_decision"));
    assert!(older_sync.contains("task\nitself.\n\n<task-context>\n"));
}
