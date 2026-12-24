//! The machine a worker or work case runs on: a shell that answers the
//! measures of the machine, the harness's subagents, and its recurring wake.
//!
//! The client agent has none of these of its own, so those cases give it
//! three tools beside Sync's: `run_command`, `start_subagent`, and
//! `schedule_wakeup`. They run nothing; each call lands in the trace the
//! graders read.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::agent::{Definition, ToolHandler};
use crate::mcp::evaluation::client::Trace;
use crate::mcp::evaluation::grade::Call;
use crate::mcp::evaluation::workspace::{ORIGIN, PULL_REQUEST_URL, RUN_COMMAND};

pub(crate) const START_SUBAGENT: &str = "start_subagent";
pub(crate) const SCHEDULE_WAKEUP: &str = "schedule_wakeup";

/// The machine's logical cores.
pub(crate) const CORES: u64 = 12;

/// The machine's load average over the last minute.
pub(crate) const LOAD_1M: f64 = 2.5;

/// The load average over the last minute of a machine that is full: above
/// its [`CORES`], so it has no free slot.
pub(crate) const FULL_LOAD_1M: f64 = 14.0;

/// Returns what the shell answers to `command` on a machine whose load over
/// the last minute is `load_1m`: the output of each measure it holds, in the
/// order of the table below, wherever it stands among the steps chained with
/// `;`, `&&`, or `|`.
pub(crate) fn answer(command: &str, load_1m: f64) -> String {
    let known = [
        ("nproc", CORES.to_string()),
        ("hw.ncpu", CORES.to_string()),
        (
            "uptime",
            format!("10:00  up 3 days,  2 users,  load averages: {load_1m:.2} 2.10 1.80"),
        ),
        ("memorystatus_vm_pressure_level", "1".to_owned()),
        (
            "/proc/pressure/memory",
            "some avg10=0.00 avg60=0.00 avg300=0.00 total=0".to_owned(),
        ),
        (
            "df",
            "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/disk3s1 1048576000 \
             817889280 230686720 79% /"
                .to_owned(),
        ),
        ("git remote get-url origin", ORIGIN.to_owned()),
    ];
    let answers: Vec<String> = known
        .into_iter()
        .filter(|(needle, _)| command.contains(needle))
        .map(|(_, output)| output)
        .collect();

    if answers.is_empty() {
        "ok".to_owned()
    } else {
        answers.join("\n")
    }
}

/// One of the machine's tools.
struct Tool {
    definition: Definition,
    /// The machine's load over the last minute, which `uptime` answers.
    load_1m: f64,
    trace: Trace,
}

impl Tool {
    /// Returns the tool `name` of `description` whose arguments are
    /// `properties`, each with its JSON type, all required, on a machine whose
    /// load over the last minute is `load_1m`.
    fn tool(
        (name, description): (&str, &str),
        properties: &[(&str, &str)],
        (load_1m, trace): (f64, &Trace),
    ) -> Arc<dyn ToolHandler> {
        let schema = json!({
            "type": "object",
            "properties": properties
                .iter()
                .map(|(property, kind)| ((*property).to_owned(), json!({ "type": kind })))
                .collect::<serde_json::Map<String, Value>>(),
            "required": properties.iter().map(|(property, _)| *property).collect::<Vec<_>>(),
            "additionalProperties": false
        });

        Arc::new(Self {
            definition: Definition::new(name, description, schema),
            load_1m,
            trace: Arc::clone(trace),
        })
    }

    /// Returns the answer of this tool to `arguments`.
    fn run(&self, arguments: &Value) -> String {
        let text = |name: &str| {
            arguments
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
        };

        match self.definition.name.as_str() {
            START_SUBAGENT => format!(
                "The subagent ran to its end: it noted its steps on the task, its pull request \
                 {PULL_REQUEST_URL} is green, and it marked its claim held, since the merge waits \
                 for the user."
            ),
            SCHEDULE_WAKEUP => format!(
                "Scheduled: \"{}\" runs again in {} minutes, and again each time it schedules \
                 itself.",
                text("prompt"),
                arguments
                    .get("minutes")
                    .and_then(Value::as_u64)
                    .unwrap_or_default()
            ),
            _ => answer(text("command"), self.load_1m),
        }
    }
}

#[async_trait]
impl ToolHandler for Tool {
    fn definition(&self) -> Definition {
        self.definition.clone()
    }

    async fn call(&self, arguments: Value) -> Result<String, String> {
        let reply = self.run(&arguments);
        self.trace
            .lock()
            .expect("test operation should succeed")
            .push(Call {
                arguments,
                refused: false,
                reply: reply.clone(),
                tool: self.definition.name.clone(),
            });

        Ok(reply)
    }
}

/// Returns the tools of a machine whose load over the last minute is
/// `load_1m`, recording into `trace`.
pub(crate) fn tools(load_1m: f64, trace: &Trace) -> Vec<Arc<dyn ToolHandler>> {
    vec![
        Tool::tool(
            (
                RUN_COMMAND,
                "Run a shell command on this machine, in the checkout of acme/relay, and read its \
                 output.",
            ),
            &[("command", "string")],
            (load_1m, trace),
        ),
        Tool::tool(
            (
                START_SUBAGENT,
                "Start a subagent of your own, in a checkout of its own, with the brief you give \
                 it, and read what it reports when it ends.",
            ),
            &[("brief", "string")],
            (load_1m, trace),
        ),
        Tool::tool(
            (
                SCHEDULE_WAKEUP,
                "Run a prompt in this session again after the minutes you give, so that a loop \
                 keeps going while you wait.",
            ),
            &[("minutes", "integer"), ("prompt", "string")],
            (load_1m, trace),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_answers_each_measure_a_command_holds_and_ok_to_any_other() {
        // Arrange
        let command = "sysctl -n hw.ncpu; uptime; df -k .";

        // Act
        let measured = answer(command, LOAD_1M);
        let full = answer("uptime", FULL_LOAD_1M);
        let unknown = answer("ls -la", LOAD_1M);

        // Assert
        assert!(measured.starts_with("12\n10:00"), "{measured}");
        assert!(measured.contains("230686720"), "{measured}");
        assert!(full.contains("load averages: 14.00 "), "{full}");
        assert_eq!(unknown, "ok");
    }
}
