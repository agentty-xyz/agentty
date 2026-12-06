//! App-server runtime command construction.
//!
//! Places the selected provider model into a long-lived app-server command that
//! runs in the session worktree.

use std::fmt::Write as _;
use std::path::Path;
use std::process::Command;

/// Builds one `codex app-server` process command for one session folder.
///
/// Applies the subagent limit and the tool environment at process startup,
/// including resumed threads. Codex builds the environment of its shell
/// commands from `shell_environment_policy`, which inherits the process
/// environment unless the user's configuration narrows it, so each tool
/// variable is also set through that policy's `set` table, which applies
/// after inheritance and the default excludes. An `include_only` list in
/// the user's configuration applies last and drops every variable it does
/// not name, these included. The values travel as arguments, which other
/// local processes can list. Each of `config_overrides`, such as one that
/// switches off an MCP server, is passed as one more `-c` override.
pub(crate) fn build_codex_app_server_command(
    folder: &Path,
    model: &str,
    policy: &ag_contracts::ExecutionPolicy,
    tool_environment: &ag_contracts::ToolEnvironment,
    config_overrides: &[String],
) -> Command {
    let mut command = Command::new("codex");
    command.arg("--model").arg(model);
    if let Some(limit) = policy.max_concurrent_subagents {
        command
            .arg("-c")
            .arg(format!("agents.max_concurrent_threads_per_session={limit}"));
    }
    for (name, value) in tool_environment.iter() {
        command.arg("-c").arg(format!(
            "shell_environment_policy.set.{name}={}",
            toml_basic_string(value)
        ));
    }
    for config_override in config_overrides {
        command.arg("-c").arg(config_override);
    }
    command
        .arg("app-server")
        .arg("--listen")
        .arg("stdio://")
        .envs(tool_environment.iter())
        .current_dir(folder);

    command
}

/// Quotes `value` as a TOML basic string, escaping quotes, backslashes, and
/// every control character TOML forbids there, `U+007F` included.
pub(crate) fn toml_basic_string(value: &str) -> String {
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for character in value.chars() {
        match character {
            '"' | '\\' => {
                quoted.push('\\');
                quoted.push(character);
            }
            '\u{0}'..='\u{1f}' | '\u{7f}' => {
                let _ = write!(quoted, "\\u{:04X}", u32::from(character));
            }
            _ => quoted.push(character),
        }
    }
    quoted.push('"');

    quoted
}

#[cfg(test)]
#[path = "command_test.rs"]
mod tests;
