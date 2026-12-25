//! Tests that a session's agent cannot confirm a changed decision on the
//! session's own task, and learns what to do instead.

use serde_json::json;

use super::held_task;
use crate::infra::sync_mcp_proxy::coordinate_tool_call;

#[test]
fn a_confirmed_finish_of_the_held_task_is_refused_and_says_who_confirms() {
    // Arrange
    let held = held_task();
    let refusal_of = |arguments| {
        let mut request = json!({
            "id": 7,
            "jsonrpc": "2.0",
            "method": "tools/call",
            "params": { "name": "finish_task", "arguments": arguments },
        });
        let refusal = coordinate_tool_call(&mut request, "agentty", Some(&held))
            .expect("the finish should be refused");

        refusal["result"]["content"][0]["text"]
            .as_str()
            .expect("error text")
            .to_string()
    };

    // Act
    let plain = refusal_of(json!({ "number": 42 }));
    let confirmed = refusal_of(json!({ "number": 42, "work_follows_change": true }));

    // Assert
    assert!(!plain.contains("changed decision"));
    assert_eq!(
        confirmed,
        format!(
            "{plain} Agentty finishes the task when the session ends, and the user then confirms \
             that the work follows a changed decision: make the work follow the new answer, and \
             tell the user whether it does."
        )
    );
}
