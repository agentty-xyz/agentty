//! Tool handlers, the built-in repository tools, and their typed arguments.
//!
//! A turn offers exactly the tools of its [`ToolSet`]: host
//! [`ToolHandler`]s and the built-in `read`, `write`, and `bash` handlers.
//! Every call runs through the handler of its name; a turn whose set holds
//! no tool offers none. Repository access goes through a validated
//! `Repository` and an injectable [`FileSystem`].

use std::borrow::Cow;
use std::fmt;
use std::num::NonZeroU64;

use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Number, Value, json};
use thiserror::Error;

pub use crate::argument_repair::ArgumentRepair;
use crate::bash::{
    BashArguments, BashConfig, Capability, Enforcement, MAX_OUTSIDE_SANDBOX_REASON_CHARS,
};
pub use crate::file_system::{FileSystem, LocalFileSystem};
pub use crate::read::{ReadError, ReadOutput};
pub use crate::tool_handler::{
    ToolContext, ToolEffects, ToolError, ToolHandler, ToolOutput, ToolSet, ToolSetBuilder,
    ToolSetError,
};
pub use crate::write::{WriteError, WriteOutput};
use crate::{ComparisonBase, argument_repair, model, schema_contract, write};

/// `bash` isolation clause when the executor enforces nothing.
const BASH_UNSANDBOXED: &str = "Run Bash on the host without a sandbox: commands have the host \
                                process's own file and network access.";
/// `bash` isolation clause when only the filesystem policy is enforced.
const BASH_FILE_SYSTEM_SANDBOX: &str = "Run Bash in a host filesystem sandbox: workspace reads \
                                        are allowed, writes need host grants, and network access \
                                        is unrestricted.";
/// `bash` isolation clause when filesystem and network policy are enforced.
const BASH_FULL_SANDBOX: &str = "Run Bash in the host sandbox: workspace reads are allowed, \
                                 writes need host grants, and network access is denied.";
/// `bash` clause on the repository's Git metadata, which every enforcing
/// executor keeps read-only.
const BASH_READ_ONLY_GIT: &str =
    "Git metadata is read-only: `git status`, `git diff`, and `git log` work, but staging, \
     committing, stashing, and creating or switching branches fail. Do not retry them; the host \
     commits your changes after the turn. Hook runners that stash the work tree fail the same \
     way; pass explicit files (e.g. `--files <paths>`).";
/// `bash` clause naming the granted temporary directory, for an enforcing
/// executor whose configuration has one.
const BASH_TEMPORARY_DIRECTORY: &str = "Write scratch files under `$TMPDIR`, not `/tmp`.";
/// Start of the `bash` clause naming programs excluded from the sandbox.
const BASH_EXCLUDED_PREFIX: &str = "Programs excluded from the sandbox:";
/// End of the `bash` clause naming programs excluded from the sandbox.
const BASH_EXCLUDED_SUFFIX: &str = "A command that starts with one of them and consists only of \
                                    plain words, with no quotes, `$`, globs, `~`, or shell \
                                    operators, runs without a shell outside the sandbox with the \
                                    host's full access once the user explicitly approves it; \
                                    otherwise it runs inside the sandbox.";
/// `bash` clause offering `outside_sandbox_reason` where the configuration
/// honours the model's requests to run commands outside the sandbox.
const BASH_UNSANDBOXED_REQUESTS: &str =
    "If the sandbox blocks a command that genuinely needs to run outside it, call `bash` again \
     with the same command and `outside_sandbox_reason`. The command then runs outside the \
     sandbox, with the user's full access, only if the user approves.";
/// Schema description of the `bash` `outside_sandbox_reason` argument.
const BASH_REASON_PARAMETER: &str = "Why the command must run outside the sandbox, shown to the \
                                     user. Omit it for commands that work inside the sandbox.";
/// `bash` limits that hold for every executor.
const BASH_LIMITS: &str = "Output and duration are bounded; long output keeps each stream's start \
                           and end. Applied writes are not rolled back.";
/// `read` description. Each rule is stated once, here or on the field it
/// constrains, and nothing the schema's types, enums, and `required` say is
/// repeated; `tool_test.rs` bounds the size of every built-in definition.
const READ_DESCRIPTION: &str = "Inspect the repository with one read-only action. Paths are \
                                relative to the repository root; absolute paths inside it also \
                                work. When a result is truncated, continue `file` or `show` from \
                                its `next_offset` and narrow any other action.";
/// Schema description of the `read` `action` argument.
const READ_ACTION_PARAMETER: &str = "`file` reads worktree text at `path`; `list` lists files \
                                     under `path`; `search` finds lines containing `query`; \
                                     `diff` shows changes from the comparison base; `show` reads \
                                     `path` at revision `side`.";
/// Schema description of the `read` `action` argument without a
/// comparison base.
const READ_ACTION_PARAMETER_WITHOUT_BASE: &str =
    "`file` reads worktree text at `path`; `list` lists files under `path`; `search` finds lines \
     containing `query`; `show` reads `path` at the `head` commit.";
/// Schema description of the `read` `path` argument.
const READ_PATH_PARAMETER: &str = "File or directory, such as `src/lib.rs`. Required for `file` \
                                   and `show`; narrows the other actions.";
/// Schema description of the `read` `query` argument.
const READ_QUERY_PARAMETER: &str = "Required for `search`: literal text, not a regular \
                                    expression, such as an identifier or an exact error string.";
/// Schema description of the `read` `ignore_case` argument.
const READ_IGNORE_CASE_PARAMETER: &str =
    "`search` only: true matches any letter case; case-sensitive otherwise.";
/// Schema description of the `read` `side` argument.
const READ_SIDE_PARAMETER: &str =
    "Required for `show`: `head` is the latest commit, `base` the comparison base.";
/// Schema description of the `read` `side` argument without a comparison
/// base.
const READ_SIDE_PARAMETER_WITHOUT_BASE: &str = "Required for `show`: `head` is the latest commit.";
/// Schema description of the `read` `offset` argument.
const READ_OFFSET_PARAMETER: &str = "`file` and `show` only: one-based first line.";
/// Schema description of the `read` `limit` argument.
const READ_LIMIT_PARAMETER: &str =
    "Max lines of `file` or `show`, paths of `list`, or matches of `search` to return.";
/// `read` path a corrected example call names when the rejected call had no
/// usable one.
const READ_EXAMPLE_PATH: &str = "src/lib.rs";
/// `read` query a corrected example call names when the rejected call had
/// none.
const READ_EXAMPLE_QUERY: &str = "text to find";
/// Longest path or query, in characters, that rejection feedback repeats.
const MAX_READ_ECHO_CHARS: usize = 256;
const BASH_NAME: &str = "bash";
const READ_NAME: &str = "read";
const MAX_PATCH_BYTES: usize = 1024 * 1024;
const MAX_PATH_BYTES: usize = 4 * 1024;
const MAX_QUERY_BYTES: usize = 4 * 1024;
/// Longest tool-call identifier, in UTF-8 bytes.
pub(crate) const MAX_TOOL_CALL_ID_BYTES: usize = 1024;
/// Longest value, as JSON text, replayed for a key a tool accepts and
/// ignores.
const MAX_IGNORED_ARGUMENT_BYTES: usize = 64;
/// Corrective feedback for a read path that is not a safe repository path.
const INVALID_READ_PATH: &str = "path must be relative to the repository root, or absolute inside \
                                 it, without empty, `.`, `..`, or `.git` components; omit it to \
                                 inspect the repository root";
pub(crate) const MAX_TOOL_RESULT_BYTES: usize = 64 * 1024;
const WRITE_DESCRIPTION: &str = concat!(
    "Apply one unified diff to one repository-relative text file. Hunk line counts are taken ",
    "from the hunk body. Copy context and removed lines exactly: a hunk that does not match at ",
    "its `@@` line applies only where it matches exactly one place, so add context when lines ",
    "repeat. A hunk with only `+` lines needs a `-N,0` header to insert after line N. To create ",
    "an empty file, send only `--- /dev/null` and `+++ b/<path>` headers. An applied write ",
    "returns `current`: the changed lines and their context as they are now, so the file need ",
    "not be read again."
);
const WRITE_NAME: &str = "write";
/// Function name of the tool a turn that delegates offers.
pub(crate) const DELEGATE_NAME: &str = "delegate";
/// `delegate` description: when to hand work over, that the helper knows
/// only the question, and the form of its checked answer.
const DELEGATE_DESCRIPTION: &str =
    "Ask a helper to search and read the repository in its own context and return only a short \
     answer, so the files it reads stay out of yours. The helper is read-only and sees nothing of \
     this conversation. Use it for a question that would take several reads to answer; read a \
     file you already know directly. It answers in JSON: a `summary` and `locations` (`path`, \
     `line`, `quote`). Each quote is checked against its file: `status` is `verified` when all \
     match, `not_found` when the helper found nothing, and `unverified` otherwise.";
/// Schema description of the `delegate` `question` argument.
const DELEGATE_QUESTION_PARAMETER: &str =
    "What to find out, self-contained: name the paths, identifiers, or text you already know.";

/// A built-in tool, bound to a turn's repository and options when the turn
/// starts and dispatched, like every tool, through its handler. Variants
/// are declared, and so ordered, in their advertised order.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Builtin {
    Read,
    Write,
    Bash,
}

impl Builtin {
    /// The built-in tools in their advertised order.
    pub(crate) const ALL: [Self; 3] = [Self::Read, Self::Write, Self::Bash];

    /// Returns the built-in tool named `name`, if any.
    pub(crate) fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|builtin| builtin.name() == name)
    }

    /// Returns the function name advertised to models.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Bash => BASH_NAME,
            Self::Read => READ_NAME,
            Self::Write => WRITE_NAME,
        }
    }

    /// Returns the full schema of every argument this tool decodes, with its
    /// validation keywords, whatever a turn's options leave out of the
    /// definition it advertises.
    fn parameters(self) -> Value {
        match self {
            Self::Bash => bash_parameters(true),
            Self::Read => read_parameters(true),
            Self::Write => write_parameters(),
        }
    }

    /// Decodes this tool's JSON arguments text, an arguments object first
    /// repaired against [`Self::parameters`], and returns the kinds of
    /// repair made beside what the repaired arguments decode to.
    fn decode(
        self,
        arguments: &str,
    ) -> (
        Vec<ArgumentRepair>,
        Result<ToolArguments, serde_json::Error>,
    ) {
        let (repairs, repaired) = self.repaired(arguments).unzip();
        let arguments = repaired.as_deref().unwrap_or(arguments);
        let decoded = match self {
            Self::Bash => serde_json::from_str(arguments).map(ToolArguments::Bash),
            Self::Read => serde_json::from_str(arguments).map(ToolArguments::Read),
            Self::Write => serde_json::from_str(arguments).map(ToolArguments::Write),
        };

        (repairs.unwrap_or_default(), decoded)
    }

    /// Returns the kinds of repair [`argument_repair::repair`] makes to
    /// the arguments object `arguments` for this tool, and the object as
    /// repaired; `None` for arguments it leaves as they are, or that are
    /// no JSON object.
    fn repaired(self, arguments: &str) -> Option<(Vec<ArgumentRepair>, String)> {
        let mut value = serde_json::from_str::<Value>(arguments).ok()?;
        if !value.is_object() {
            return None;
        }
        let repairs = argument_repair::repair(&self.parameters(), &mut value);

        (!repairs.is_empty()).then(|| (repairs, value.to_string()))
    }
}

/// Provider-neutral definition of a native model tool.
///
/// Definitions describe only the wire contract advertised to a model. They do
/// not execute tools or access the filesystem; a [`ToolHandler`] pairs one
/// with its execution.
///
/// A built-in tool advertises its parameters without the keywords that only
/// constrain values, such as `pattern` or `maxLength`: the harness checks
/// those itself when it decodes a call, and leaving them out keeps every
/// request's tool definitions small.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolDefinition {
    description: String,
    name: Cow<'static, str>,
    parameters: Value,
    /// The full schema a built-in tool's arguments are repaired and
    /// validated against, with the keywords `parameters` leaves out; `None`
    /// when that is `parameters` itself. Boxed, as host tools carry none.
    validation: Option<Box<Value>>,
}

/// Why [`ToolDefinition::new`] rejected a definition.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
#[non_exhaustive]
pub enum ToolDefinitionError {
    /// The name is not 1 to 64 ASCII letters, digits, `_`, or `-`, the
    /// function names every supported provider accepts and replays.
    #[error("tool name `{name}` must be 1 to 64 ASCII letters, digits, `_`, or `-`")]
    InvalidName {
        /// The rejected name, bounded.
        name: String,
    },
    /// The parameters are not a JSON Schema object with `"type": "object"`.
    #[error("tool parameters must be a JSON Schema object with \"type\": \"object\"")]
    InvalidParameters,
}

impl ToolDefinition {
    /// Defines a host-provided function tool named `name`, described to the
    /// model by `description`, whose arguments follow the JSON Schema
    /// `parameters`.
    ///
    /// The harness sends the definition as given and does not validate
    /// call arguments against `parameters`; the handler decodes them. It
    /// first repairs them where `parameters` leaves one reading: a string
    /// holding JSON of the declared type is decoded, and an optional
    /// property sent as a `null` or empty string the schema excludes is
    /// left out. Undeclared properties reach the handler as sent.
    ///
    /// # Errors
    /// Returns [`ToolDefinitionError`] for a name providers cannot replay or
    /// parameters that are not an object schema.
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        parameters: Value,
    ) -> Result<Self, ToolDefinitionError> {
        let name = name.into();
        if !ag_router::is_valid_function_name(&name) {
            return Err(ToolDefinitionError::InvalidName {
                name: schema_contract::bounded_diagnostic(name),
            });
        }
        if parameters.get("type") != Some(&json!("object")) {
            return Err(ToolDefinitionError::InvalidParameters);
        }

        Ok(Self {
            description: description.into(),
            name: Cow::Owned(name),
            parameters,
            validation: None,
        })
    }

    /// Defines the built-in tool `name`, described by `description`, whose
    /// arguments follow the full JSON Schema `schema`.
    fn builtin(name: &'static str, description: String, schema: Value) -> Self {
        Self {
            description,
            name: Cow::Borrowed(name),
            parameters: Value::Null,
            validation: None,
        }
        .with_schema(schema)
    }

    /// Returns this definition validating arguments against the full
    /// `schema` and advertising it without its validation keywords.
    fn with_schema(mut self, schema: Value) -> Self {
        self.parameters = advertised_schema(&schema);
        self.validation = Some(Box::new(schema));

        self
    }

    /// Defines shell source; the host fixes executable, grants, and limits.
    /// The description states exactly the isolation `enforcement` provides,
    /// including, for an enforcing executor, that Git metadata is read-only
    /// and the host commits.
    pub fn bash(enforcement: Enforcement) -> Self {
        let isolation = match enforcement {
            Enforcement::None => BASH_UNSANDBOXED.to_string(),
            Enforcement::FileSystem => format!("{BASH_FILE_SYSTEM_SANDBOX} {BASH_READ_ONLY_GIT}"),
            Enforcement::FileSystemAndNetwork => {
                format!("{BASH_FULL_SANDBOX} {BASH_READ_ONLY_GIT}")
            }
        };

        Self::builtin(
            BASH_NAME,
            format!("{isolation} {BASH_LIMITS}"),
            bash_parameters(false),
        )
    }

    /// Defines shell source as [`Self::bash`] does for `configuration`'s
    /// enforcement, also pointing scratch files at a granted temporary
    /// directory, naming the programs whose simple commands run
    /// outside the sandbox once approved, so the description never
    /// presents them as sandboxed, and offering `outside_sandbox_reason`
    /// when the configuration honours the model's requests to leave it.
    pub(crate) fn bash_for(configuration: &BashConfig) -> Self {
        let mut definition = Self::bash(configuration.enforcement());
        if configuration.enforcement() == Enforcement::None {
            return definition;
        }
        if configuration.snapshot.temporary_directory.is_some() {
            definition.description =
                format!("{} {BASH_TEMPORARY_DIRECTORY}", definition.description);
        }
        let programs = configuration
            .snapshot
            .excluded_commands
            .keys()
            .map(|program| format!("`{program}`"))
            .collect::<Vec<_>>();
        if !programs.is_empty() {
            definition.description = format!(
                "{} {BASH_EXCLUDED_PREFIX} {}. {BASH_EXCLUDED_SUFFIX}",
                definition.description,
                programs.join(", ")
            );
        }
        if configuration
            .snapshot
            .grants(Capability::UnsandboxedRequests)
        {
            definition.description =
                format!("{} {BASH_UNSANDBOXED_REQUESTS}", definition.description);
            definition = definition.with_schema(bash_parameters(true));
        }

        definition
    }

    /// Defines the native `read` function tool.
    ///
    /// Optional arguments are declared without `null`: no transport sends
    /// tool schemas in strict mode, which alone would need every field
    /// required and nullable, and a nullable type invites an explicit
    /// `null` for a field the chosen action requires. The decoder still
    /// reads `null` as a field left out.
    pub fn read() -> Self {
        Self::builtin(
            READ_NAME,
            READ_DESCRIPTION.to_string(),
            read_parameters(true),
        )
    }

    /// Defines the read capabilities available with the turn's selected base.
    pub fn read_with_comparison_base(base: Option<&ComparisonBase>) -> Self {
        let mut definition = Self::read();
        if let Some(base) = base {
            definition.description =
                format!("{READ_DESCRIPTION} Comparison base OID: {}.", base.oid());
        } else {
            definition = definition.with_schema(read_parameters(false));
        }

        definition
    }

    /// Defines the native `write` function tool.
    pub fn write() -> Self {
        Self::builtin(
            WRITE_NAME,
            WRITE_DESCRIPTION.to_string(),
            write_parameters(),
        )
    }

    /// Defines the `delegate` function tool, which a turn offers only when
    /// its options enable delegation ([`crate::Delegation`]); it is no
    /// [`Builtin`], so no [`ToolSet`] holds it.
    pub(crate) fn delegate() -> Self {
        Self::builtin(
            DELEGATE_NAME,
            DELEGATE_DESCRIPTION.to_string(),
            json!({
                "type": "object",
                "properties": {
                    "question": {
                        "type": "string",
                        "minLength": 1,
                        "description": DELEGATE_QUESTION_PARAMETER
                    }
                },
                "required": ["question"],
                "additionalProperties": false
            }),
        )
    }

    /// Returns the description sent with the native function definition.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the native function name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the JSON Schema for the native function arguments, as it is
    /// sent to models.
    pub fn parameters(&self) -> &Value {
        &self.parameters
    }

    /// Returns the JSON Schema arguments are repaired and validated against:
    /// a built-in tool's full schema, with the validation keywords
    /// [`Self::parameters`] leaves out, or a host tool's parameters.
    pub(crate) fn validation_parameters(&self) -> &Value {
        self.validation.as_deref().unwrap_or(&self.parameters)
    }
}

/// Keywords of a built-in tool's schema that only constrain values and
/// that the harness checks itself when it decodes a call, so the schema
/// sent to models leaves them out. No provider sends tool schemas in a
/// strict mode that needs them.
const VALIDATION_KEYWORDS: [&str; 6] = [
    "maxLength",
    "maximum",
    "minLength",
    "minimum",
    "not",
    "pattern",
];

/// Returns `schema` without its [`VALIDATION_KEYWORDS`], also in the
/// schemas of its `properties` and `items`.
fn advertised_schema(schema: &Value) -> Value {
    let Value::Object(keywords) = schema else {
        return schema.clone();
    };

    Value::Object(
        keywords
            .iter()
            .filter(|(keyword, _)| !VALIDATION_KEYWORDS.contains(&keyword.as_str()))
            .map(|(keyword, value)| {
                let value = match value {
                    Value::Object(properties) if keyword == "properties" => Value::Object(
                        properties
                            .iter()
                            .map(|(name, property)| (name.clone(), advertised_schema(property)))
                            .collect(),
                    ),
                    items if keyword == "items" => advertised_schema(items),
                    value => value.clone(),
                };

                (keyword.clone(), value)
            })
            .collect(),
    )
}

/// Returns the full `bash` arguments schema, declaring
/// `outside_sandbox_reason` when `outside_sandbox_reason` is set.
fn bash_parameters(outside_sandbox_reason: bool) -> Value {
    let mut schema = json!({
        "type": "object",
        "properties": {
            "command": {"type": "string", "minLength": 1, "maxLength": 65536}
        },
        "required": ["command"],
        "additionalProperties": false
    });
    if outside_sandbox_reason {
        schema["properties"]["outside_sandbox_reason"] = json!({
            "type": "string",
            "minLength": 1,
            "maxLength": MAX_OUTSIDE_SANDBOX_REASON_CHARS,
            "description": BASH_REASON_PARAMETER
        });
    }

    schema
}

/// Returns the full `read` arguments schema, offering `diff` and the `base`
/// side only with a comparison base.
fn read_parameters(comparison_base: bool) -> Value {
    let (actions, action, sides, side) = if comparison_base {
        (
            json!(["file", "list", "search", "diff", "show"]),
            READ_ACTION_PARAMETER,
            json!(["base", "head"]),
            READ_SIDE_PARAMETER,
        )
    } else {
        (
            json!(["file", "list", "search", "show"]),
            READ_ACTION_PARAMETER_WITHOUT_BASE,
            json!(["head"]),
            READ_SIDE_PARAMETER_WITHOUT_BASE,
        )
    };

    json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": actions,
                "description": action
            },
            "path": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_PATH_BYTES,
                "pattern": "^[^\\\\\\u0000]*$",
                "not": {
                    "type": "string",
                    "pattern": "(^|/)\\.[gG][iI][tT](/|$)"
                },
                "description": READ_PATH_PARAMETER
            },
            "query": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_QUERY_BYTES,
                "pattern": "^[^\\u0000]*$",
                "description": READ_QUERY_PARAMETER
            },
            "ignore_case": {
                "type": "boolean",
                "description": READ_IGNORE_CASE_PARAMETER
            },
            "side": {
                "type": "string",
                "enum": sides,
                "description": side
            },
            "offset": {
                "type": "integer",
                "minimum": 1,
                "maximum": u64::MAX,
                "description": READ_OFFSET_PARAMETER
            },
            "limit": {
                "type": "integer",
                "minimum": 1,
                "maximum": u64::MAX,
                "description": READ_LIMIT_PARAMETER
            }
        },
        "required": ["action"],
        "additionalProperties": false
    })
}

/// Returns the full `write` arguments schema.
fn write_parameters() -> Value {
    json!({
        "type": "object",
        "properties": {
            "path": repository_path_schema(),
            "patch": {
                "type": "string",
                "minLength": 1,
                "maxLength": MAX_PATCH_BYTES
            }
        },
        "required": ["path", "patch"],
        "additionalProperties": false
    })
}

fn repository_path_schema() -> Value {
    json!({
        "type": "string",
        "minLength": 1,
        "maxLength": MAX_PATH_BYTES,
        "pattern": "^(?:[^./\\\\\\u0000][^/\\\\\\u0000]*|\\.[^./\\\\\\u0000][^/\\\\\\u0000]*|\\.\\.[^/\\\\\\u0000]+)(?:/(?:[^./\\\\\\u0000][^/\\\\\\u0000]*|\\.[^./\\\\\\u0000][^/\\\\\\u0000]*|\\.\\.[^/\\\\\\u0000]+))*$",
        "not": {
            "type": "string",
            "pattern": "(^|/)\\.[gG][iI][tT](/|$)"
        }
    })
}

/// Provider-neutral model request for one native tool invocation.
#[derive(Clone, Eq, PartialEq)]
pub struct ToolCall {
    arguments: ToolArguments,
    assistant_text: Option<String>,
    id: String,
    reasoning_content: Option<String>,
    /// The reasoning state the provider returned on the assistant message
    /// carrying this call, replayed on that message to that provider, model,
    /// and server only (see [`ag_router::ReasoningDetails`]).
    /// Boxed, as most calls carry none.
    reasoning_details: Option<Box<ag_router::ReasoningDetails>>,
    /// The kinds of repair decoding made to a built-in tool's arguments;
    /// none for arguments kept verbatim for a host tool, which are
    /// repaired when its handler runs.
    repairs: Vec<ArgumentRepair>,
    /// The decoded arguments object as the model wrote it: its keys, their
    /// order, and their values, as compact JSON. `None` for arguments kept
    /// verbatim as malformed or unknown.
    sent: Option<String>,
    /// The signature the provider returned with this call, replayed with it
    /// to that provider, model, and server only (see
    /// [`ag_router::ThoughtSignature`]).
    /// Boxed, as most calls carry none.
    thought_signature: Option<Box<ag_router::ThoughtSignature>>,
}

impl ToolCall {
    /// Decodes a tool call returned by a model adapter.
    ///
    /// The call identifier must contain non-whitespace text and be at most
    /// 1,024 UTF-8 bytes. Accepted identifiers are preserved verbatim.
    /// Arguments and optional provider reasoning are bounded before decoding.
    /// Arguments sent as a JSON string that holds the arguments object are
    /// decoded from that string. An arguments object is repaired where the
    /// tool's schema leaves one reading of it: a string holding a number or
    /// boolean becomes that value, and an optional field sent as `null` or
    /// as an empty string is read as left out. Decoded arguments keep the
    /// keys the model sent, in the order it sent them, for
    /// [`Self::arguments_json`] to replay, whatever the repair changed.
    /// Arguments the tool cannot decode, such as invalid JSON, an unknown
    /// field, an oversized read path, or an unsafe write path, are kept
    /// verbatim as [`MalformedArguments`] so the harness answers the call
    /// with an error result instead of running it. Structurally valid
    /// read-action mistakes, including unsafe read paths, are retained for
    /// corrective tool feedback. The harness separately enforces tool
    /// permissions, repository containment, batch identifiers, and execution
    /// limits. A call naming no built-in tool, such as a tool the model
    /// invented, is kept as an [`UnknownToolCall`] so the harness answers it
    /// with a correctable result listing the available tools; a name that
    /// providers could not replay, such as `container.exec`, is kept with
    /// each other character replaced by `_` and cut to 64 characters.
    ///
    /// # Errors
    /// Returns [`crate::ModelError`] for an invalid call identifier, an empty
    /// name, or oversized content.
    pub fn from_json(
        id: String,
        name: &str,
        arguments: &str,
        reasoning_content: Option<String>,
    ) -> Result<Self, model::ModelError> {
        if id.len() > MAX_TOOL_CALL_ID_BYTES || id.trim().is_empty() {
            return Err(model::ModelError::InvalidToolCallId);
        }

        schema_contract::ensure_content_size(arguments)
            .map_err(model::ModelError::from_validation)?;
        if let Some(reasoning_content) = &reasoning_content {
            schema_contract::ensure_content_size(reasoning_content)
                .map_err(model::ModelError::from_validation)?;
        }
        let tool = match Builtin::named(name) {
            Some(builtin) => builtin,
            None if let Some(replayable) = ag_router::replayable_function_name(name) => {
                return Ok(Self {
                    arguments: ToolArguments::Unknown(UnknownToolCall {
                        renamed: replayable != name,
                        name: replayable,
                        raw: arguments.to_string(),
                    }),
                    assistant_text: None,
                    id,
                    reasoning_content,
                    reasoning_details: None,
                    repairs: Vec::new(),
                    sent: None,
                    thought_signature: None,
                });
            }
            None => {
                return Err(model::ModelError::UnsupportedToolName {
                    name: schema_contract::bounded_diagnostic(name),
                });
            }
        };
        // Some models send the arguments object JSON-encoded as a string; it
        // is decoded once more, and its own failure names the model's
        // actual mistake. Any other string keeps the original error.
        let (mut repairs, decoded) = tool.decode(arguments);
        let decoded = decoded
            .map(|decoded| (Self::as_sent(arguments, &decoded), decoded))
            .or_else(|error| match serde_json::from_str::<String>(arguments) {
                Ok(inner) if inner.trim_start().starts_with('{') => {
                    let (inner_repairs, decoded) = tool.decode(&inner);
                    repairs = inner_repairs;

                    decoded.map(|decoded| (Self::as_sent(&inner, &decoded), decoded))
                }
                _ => Err(error),
            });
        let (sent, arguments) = decoded.unwrap_or_else(|error| {
            let malformed = ToolArguments::Malformed(MalformedArguments {
                raw: arguments.to_string(),
                reason: schema_contract::bounded_diagnostic(error),
                tool,
            });

            (None, malformed)
        });

        Ok(Self {
            arguments,
            assistant_text: None,
            id,
            reasoning_content,
            reasoning_details: None,
            repairs,
            sent,
            thought_signature: None,
        })
    }

    /// Returns the arguments object `text`, which decoded as `decoded`, as
    /// compact JSON with the keys it holds in the order it holds them.
    ///
    /// A key the tool accepts and ignores, such as a `bash` `timeout`, is
    /// kept only with a scalar of at most [`MAX_IGNORED_ARGUMENT_BYTES`]
    /// bytes, so an ignored value cannot grow the replayed history. `None`
    /// for arguments sent as anything but a JSON object, such as an array
    /// of the fields in order, which replay in their canonical form.
    fn as_sent(text: &str, decoded: &ToolArguments) -> Option<String> {
        let Ok(Value::Object(mut sent)) = serde_json::from_str::<Value>(text) else {
            return None;
        };
        let canonical = decoded.canonical().ok()?;
        let canonical = serde_json::from_str::<Map<String, Value>>(&canonical).ok()?;
        sent.retain(|name, value| {
            canonical.contains_key(name)
                || (!value.is_array()
                    && !value.is_object()
                    && value.to_string().len() <= MAX_IGNORED_ARGUMENT_BYTES)
        });

        Some(Value::Object(sent).to_string())
    }

    /// Attaches the assistant text the model wrote beside its calls, such as
    /// running notes on what it found so far. Text that is empty or only
    /// whitespace is not kept.
    ///
    /// A response's text belongs to its first call, like its reasoning. It
    /// is stored with the call, replayed beside it, and weighed in its
    /// message; context fitting keeps it while the call's round is sent.
    ///
    /// # Errors
    /// Returns [`crate::ModelError`] for oversized text.
    pub fn with_assistant_text(mut self, text: Option<String>) -> Result<Self, model::ModelError> {
        if let Some(text) = &text {
            schema_contract::ensure_content_size(text)
                .map_err(model::ModelError::from_validation)?;
        }
        self.assistant_text = text.filter(|text| !text.trim().is_empty());

        Ok(self)
    }

    /// Attaches the signature the provider returned with this call. It is
    /// stored with the call and replayed with it, and the router sends it
    /// only to the provider, model, and server that returned it. A signature
    /// whose value is empty is not kept.
    ///
    /// # Errors
    /// Returns [`crate::ModelError`] for an oversized signature.
    pub(crate) fn with_thought_signature(
        mut self,
        signature: Option<ag_router::ThoughtSignature>,
    ) -> Result<Self, model::ModelError> {
        if let Some(signature) = &signature {
            schema_contract::ensure_content_size(signature.value())
                .map_err(model::ModelError::from_validation)?;
        }
        self.thought_signature = signature
            .filter(|signature| !signature.value().is_empty())
            .map(Box::new);

        Ok(self)
    }

    /// Returns the signature the provider returned with this call, if any.
    pub(crate) fn thought_signature(&self) -> Option<&ag_router::ThoughtSignature> {
        self.thought_signature.as_deref()
    }

    /// Attaches the reasoning state the provider returned on the assistant
    /// message carrying this call, which belongs to a response's first call
    /// like its reasoning. It is stored with the call and replayed on that
    /// message, and the router sends it only to the provider, model, and
    /// server that returned it. A value that is not a nonempty JSON array is
    /// not kept.
    ///
    /// # Errors
    /// Returns [`crate::ModelError`] for reasoning state whose JSON text is
    /// oversized.
    pub(crate) fn with_reasoning_details(
        mut self,
        details: Option<ag_router::ReasoningDetails>,
    ) -> Result<Self, model::ModelError> {
        // The whole array is kept or the call fails: a partial array would
        // not be the state the provider returned.
        if details
            .as_ref()
            .is_some_and(|details| details.json_bytes() > ag_router::RESPONSE_CONTENT_LIMIT_BYTES)
        {
            return Err(model::ModelError::ResponseContentTooLarge);
        }
        self.reasoning_details = details
            .filter(|details| {
                details
                    .value()
                    .as_array()
                    .is_some_and(|array| !array.is_empty())
            })
            .map(Box::new);

        Ok(self)
    }

    /// Returns the reasoning state the provider returned on the assistant
    /// message carrying this call, if any.
    pub(crate) fn reasoning_details(&self) -> Option<&ag_router::ReasoningDetails> {
        self.reasoning_details.as_deref()
    }

    /// Returns the typed arguments for this native tool call.
    pub fn arguments(&self) -> ToolCallArguments<'_> {
        match &self.arguments {
            ToolArguments::Bash(arguments) => ToolCallArguments::Bash(arguments),
            ToolArguments::Read(arguments) => ToolCallArguments::Read(arguments),
            ToolArguments::Write(arguments) => ToolCallArguments::Write(arguments),
            ToolArguments::Malformed(arguments) => ToolCallArguments::Malformed(arguments),
            ToolArguments::Unknown(call) => ToolCallArguments::Unknown(call),
        }
    }

    /// Returns the undecodable arguments when this call is malformed.
    pub fn malformed_arguments(&self) -> Option<&MalformedArguments> {
        match &self.arguments {
            ToolArguments::Malformed(arguments) => Some(arguments),
            ToolArguments::Bash(_)
            | ToolArguments::Read(_)
            | ToolArguments::Write(_)
            | ToolArguments::Unknown(_) => None,
        }
    }

    /// Returns the verbatim call when it names no built-in tool.
    pub fn unknown_tool(&self) -> Option<&UnknownToolCall> {
        match &self.arguments {
            ToolArguments::Unknown(call) => Some(call),
            ToolArguments::Bash(_)
            | ToolArguments::Read(_)
            | ToolArguments::Write(_)
            | ToolArguments::Malformed(_) => None,
        }
    }

    /// Returns typed `read` arguments when this is a `read` call.
    pub fn read_arguments(&self) -> Option<&ReadArguments> {
        match &self.arguments {
            ToolArguments::Read(arguments) => Some(arguments),
            ToolArguments::Write(_)
            | ToolArguments::Bash(_)
            | ToolArguments::Malformed(_)
            | ToolArguments::Unknown(_) => None,
        }
    }

    /// Replaces a `read` call's arguments with `resolved`, whose path the
    /// engine resolved before the call is recorded, and names that path in
    /// the replayed arguments too.
    pub(crate) fn resolve_read(&mut self, resolved: ReadArguments) {
        self.sent = self.arguments_with(&[("path", resolved.path_filter())]);
        self.arguments = ToolArguments::Read(resolved);
    }

    /// Returns typed `write` arguments when this is a `write` call.
    pub fn write_arguments(&self) -> Option<&WriteArguments> {
        match &self.arguments {
            ToolArguments::Read(_)
            | ToolArguments::Bash(_)
            | ToolArguments::Malformed(_)
            | ToolArguments::Unknown(_) => None,
            ToolArguments::Write(arguments) => Some(arguments),
        }
    }

    /// Returns the call identifier: the one the provider assigned, or, for
    /// a call whose provider reused an identifier its session already
    /// holds, that identifier followed by `-` and a number.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Returns this call under `id` in place of the identifier its provider
    /// assigned.
    pub(crate) fn with_id(mut self, id: String) -> Self {
        self.id = id;

        self
    }

    /// Returns the requested function name; for an [`UnknownToolCall`] it
    /// names no built-in tool.
    pub fn name(&self) -> &str {
        match &self.arguments {
            ToolArguments::Bash(_) => BASH_NAME,
            ToolArguments::Read(_) => READ_NAME,
            ToolArguments::Write(_) => WRITE_NAME,
            ToolArguments::Malformed(arguments) => arguments.tool.name(),
            ToolArguments::Unknown(call) => &call.name,
        }
    }

    /// Returns the arguments for replay to a provider: the keys the model
    /// sent, in the order it sent them, with the values it sent, as compact
    /// JSON. Arguments kept verbatim are returned as that text.
    ///
    /// A model imitates the calls in its history, so a replay that reordered
    /// keys or dropped ones sent explicitly, such as `"action":"file"`,
    /// would teach it a form it never wrote.
    ///
    /// # Errors
    /// Returns an error if the argument values cannot be serialized as JSON.
    pub fn arguments_json(&self) -> Result<String, serde_json::Error> {
        match &self.sent {
            Some(sent) => Ok(sent.clone()),
            None => self.canonical_arguments(),
        }
    }

    /// Returns the replayed arguments with each of `fields` set to its
    /// text, or removed without one, keeping every other key and the order
    /// of the keys already present; `None` for arguments that are not a
    /// JSON object.
    pub(crate) fn arguments_with(&self, fields: &[(&str, Option<&str>)]) -> Option<String> {
        let sent = self.arguments_json().ok()?;
        let mut arguments = serde_json::from_str::<Map<String, Value>>(&sent).ok()?;
        for (key, text) in fields {
            match text {
                Some(text) => {
                    arguments.insert((*key).to_string(), Value::String((*text).to_string()));
                }
                None => {
                    arguments.shift_remove(*key);
                }
            }
        }

        Some(Value::Object(arguments).to_string())
    }

    /// Serializes the validated arguments in one canonical form, whatever
    /// keys and order the model sent, for comparing calls.
    ///
    /// # Errors
    /// Returns an error if the argument values cannot be serialized as JSON.
    pub(crate) fn canonical_arguments(&self) -> Result<String, serde_json::Error> {
        self.arguments.canonical()
    }

    /// Returns the kinds of repair decoding made to a built-in tool's
    /// arguments, whether or not they then decoded; none for a call whose
    /// arguments are kept verbatim for a host tool.
    pub(crate) fn argument_repairs(&self) -> &[ArgumentRepair] {
        &self.repairs
    }

    /// Returns the arguments as the JSON object a [`ToolHandler`] receives.
    /// Blank verbatim arguments, which some providers send for a tool
    /// without parameters, read as an empty object, and a JSON string that
    /// holds the arguments object reads as that object.
    ///
    /// # Errors
    /// Returns why verbatim arguments are not a JSON object.
    pub(crate) fn arguments_value(&self) -> Result<Value, String> {
        let value = match &self.arguments {
            ToolArguments::Bash(arguments) => serde_json::to_value(arguments),
            ToolArguments::Read(arguments) => serde_json::to_value(arguments),
            ToolArguments::Write(arguments) => serde_json::to_value(arguments),
            ToolArguments::Malformed(arguments) => serde_json::from_str(&arguments.raw),
            ToolArguments::Unknown(call) if call.raw.trim().is_empty() => Ok(json!({})),
            ToolArguments::Unknown(call) => serde_json::from_str(&call.raw),
        }
        .map_err(|error| format!("failed to parse function arguments: {error}"))?;
        let value = match value {
            Value::String(text)
                if let Ok(inner @ Value::Object(_)) = serde_json::from_str::<Value>(&text) =>
            {
                inner
            }
            value => value,
        };
        if !value.is_object() {
            return Err("function arguments must be a JSON object".to_string());
        }

        Ok(value)
    }

    /// Returns optional provider reasoning needed to replay the assistant
    /// tool call. This sensitive content is redacted from debug output.
    pub fn reasoning_content(&self) -> Option<&str> {
        self.reasoning_content.as_deref()
    }

    /// Returns the assistant text written beside this call, if any. This
    /// model content is redacted from debug output.
    pub fn assistant_text(&self) -> Option<&str> {
        self.assistant_text.as_deref()
    }

    /// Returns this call with its identifier, arguments, signature, and
    /// reasoning state, replayed with `reasoning_content` and
    /// `assistant_text` instead of its own, as a request to a model of
    /// another reasoning family replays it.
    pub(crate) fn replayed_as(
        &self,
        reasoning_content: Option<String>,
        assistant_text: Option<String>,
    ) -> Self {
        Self {
            arguments: self.arguments.clone(),
            assistant_text,
            id: self.id.clone(),
            reasoning_content,
            reasoning_details: self.reasoning_details.clone(),
            repairs: self.repairs.clone(),
            sent: self.sent.clone(),
            thought_signature: self.thought_signature.clone(),
        }
    }
}

impl fmt::Debug for ToolCall {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolCall")
            .field("arguments", &self.arguments)
            .field(
                "assistant_text",
                &self.assistant_text.as_ref().map(|_| "[REDACTED]"),
            )
            .field("id", &self.id)
            .field("name", &self.name())
            .field(
                "reasoning_content",
                &self.reasoning_content.as_ref().map(|_| "[REDACTED]"),
            )
            .field("reasoning_details", &self.reasoning_details)
            .field("repairs", &self.repairs)
            .field("sent", &self.sent.as_ref().map(|_| "[REDACTED]"))
            .field("thought_signature", &self.thought_signature)
            .finish()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum ToolArguments {
    Bash(BashArguments),
    Read(ReadArguments),
    Write(WriteArguments),
    Malformed(MalformedArguments),
    Unknown(UnknownToolCall),
}

impl ToolArguments {
    /// Serializes decoded arguments in their one canonical form; arguments
    /// kept verbatim are returned as that text.
    fn canonical(&self) -> Result<String, serde_json::Error> {
        match self {
            Self::Bash(arguments) => serde_json::to_string(arguments),
            Self::Read(arguments) => serde_json::to_string(arguments),
            Self::Write(arguments) => serde_json::to_string(arguments),
            Self::Malformed(arguments) => Ok(arguments.raw.clone()),
            Self::Unknown(call) => Ok(call.raw.clone()),
        }
    }
}

/// Arguments of a built-in tool call that the tool could not decode.
///
/// The raw text is kept verbatim, so the call is journaled and replayed as
/// the model sent it, and is answered with an error result naming
/// [`Self::reason`] instead of running.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MalformedArguments {
    raw: String,
    reason: String,
    tool: Builtin,
}

impl MalformedArguments {
    /// Returns the arguments text exactly as the model sent it.
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// Returns the bounded decoding failure.
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// Returns the name of the built-in tool the model called.
    pub fn name(&self) -> &'static str {
        self.tool.name()
    }
}

/// A call naming no built-in tool: a host [`ToolHandler`]'s, or one the
/// model invented.
///
/// The arguments text is kept verbatim and the name as the model sent it
/// when providers can replay it, so the call is journaled and replayed as
/// sent. A call whose name had to be rewritten never runs a handler; like
/// a call to a tool the turn does not offer, it is answered with a
/// correctable result naming the turn's available tools.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct UnknownToolCall {
    name: String,
    raw: String,
    /// Whether `name` differs from the name the model sent.
    renamed: bool,
}

impl UnknownToolCall {
    /// Returns whether the name had to be rewritten for providers to
    /// replay it.
    pub(crate) fn renamed(&self) -> bool {
        self.renamed
    }

    /// Returns the function name as the model sent it, with characters
    /// providers cannot replay replaced by `_`.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Returns the arguments text exactly as the model sent it.
    pub fn raw(&self) -> &str {
        &self.raw
    }
}

/// Borrowed typed arguments for one native tool call.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ToolCallArguments<'a> {
    /// Arguments for sandboxed Bash.
    Bash(&'a BashArguments),
    /// Arguments for a repository read.
    Read(&'a ReadArguments),
    /// Arguments for a repository patch write.
    Write(&'a WriteArguments),
    /// Arguments the called tool could not decode; the call never runs.
    Malformed(&'a MalformedArguments),
    /// A call naming no built-in tool; the call never runs.
    Unknown(&'a UnknownToolCall),
}

/// Structurally validated arguments for one native read-only repository action.
///
/// Omitting `action` preserves the original file-read contract, and the
/// action `read` names `file`. The other fields are action-specific.
/// Unsafe paths and field combinations rejected by an action are retained
/// so the harness can return corrective tool feedback instead of executing
/// them; an absolute path is retained as such for the harness to resolve
/// against the repository root. `offset` and `limit` are advertised as
/// integers but also decode from strings holding a canonical decimal
/// integer, such as `"500"`, under the same range checks.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ReadArguments {
    #[serde(default, skip_serializing_if = "is_default")]
    action: ReadAction,
    #[serde(default, skip_serializing_if = "is_default")]
    ignore_case: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    limit: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    offset: Option<NonZeroU64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    side: Option<ReadSide>,
    #[serde(skip)]
    validation_error: Option<&'static str>,
}

impl ReadArguments {
    /// Returns the selected repository inspection action.
    pub fn action(&self) -> ReadAction {
        self.action
    }

    /// Returns whether a `search` matches its query in any letter case.
    pub fn ignore_case(&self) -> bool {
        self.ignore_case
    }

    /// Returns the optional positive maximum line count.
    pub fn limit(&self) -> Option<u64> {
        self.limit.map(NonZeroU64::get)
    }

    /// Returns the optional one-based starting line.
    pub fn offset(&self) -> Option<u64> {
        self.offset.map(NonZeroU64::get)
    }

    /// Returns the repository-relative path to read.
    pub fn path(&self) -> &str {
        self.path.as_deref().unwrap_or("")
    }

    /// Returns an optional path filter for actions that do not require a path.
    pub fn path_filter(&self) -> Option<&str> {
        self.path.as_deref()
    }

    /// Returns the literal search query for a `search` action.
    pub fn query(&self) -> Option<&str> {
        self.query.as_deref()
    }

    /// Returns the selected revision side for a `show` action.
    pub fn side(&self) -> Option<ReadSide> {
        self.side
    }

    pub(crate) fn validation_error(&self) -> Option<&'static str> {
        self.validation_error
    }

    /// Returns these arguments as the JSON object of a `read` call, for
    /// feedback on a rejected call. The action is always named, and a path
    /// or query is cut to [`MAX_READ_ECHO_CHARS`] characters. The keys follow
    /// the order the `read` schema declares them in, which is the order a
    /// model should write them in.
    pub(crate) fn call_value(&self) -> Value {
        let echoed = |text: &String| {
            let mut echoed = text.chars().take(MAX_READ_ECHO_CHARS).collect::<String>();
            if echoed.len() < text.len() {
                echoed.push('…');
            }

            echoed
        };
        let fields = json!(Self {
            path: self.path.as_ref().map(echoed),
            query: self.query.as_ref().map(echoed),
            ..self.clone()
        });
        let mut call = Map::new();
        call.insert("action".to_string(), self.action.as_str().into());
        for name in ["path", "query", "ignore_case", "side", "offset", "limit"] {
            if let Some(value) = fields.get(name) {
                call.insert(name.to_string(), value.clone());
            }
        }

        Value::Object(call)
    }

    /// Returns the fields the action requires that these arguments lack.
    pub(crate) fn missing_fields(&self) -> Vec<&'static str> {
        let pages = matches!(self.action, ReadAction::File | ReadAction::Show);

        [
            ("path", pages && self.path.is_none()),
            (
                "query",
                self.action == ReadAction::Search && self.query.is_none(),
            ),
            (
                "side",
                self.action == ReadAction::Show && self.side.is_none(),
            ),
        ]
        .into_iter()
        .filter_map(|(field, missing)| missing.then_some(field))
        .collect()
    }

    /// Returns a call its action accepts that is closest to this one: it
    /// keeps every argument the action takes, drops the others and an
    /// unsafe path, and fills a missing required one with an example value.
    pub(crate) fn corrected_example(&self) -> Self {
        let action = self.action;
        let pages = matches!(action, ReadAction::File | ReadAction::Show);
        let path = self
            .path
            .clone()
            .filter(|path| validate_repository_path(path).is_ok())
            .or_else(|| pages.then(|| READ_EXAMPLE_PATH.to_string()));
        let query = self
            .query
            .clone()
            .unwrap_or_else(|| READ_EXAMPLE_QUERY.to_string());

        Self {
            action,
            ignore_case: action == ReadAction::Search && self.ignore_case,
            limit: self.limit.filter(|_| action != ReadAction::Diff),
            offset: self.offset.filter(|_| pages),
            path,
            query: (action == ReadAction::Search).then_some(query),
            side: (action == ReadAction::Show).then(|| self.side.unwrap_or(ReadSide::Head)),
            validation_error: None,
        }
    }

    /// Returns the arguments that read up to `lines` lines of the file at
    /// `path` from its one-based line `first` on, validated like a model's.
    pub(crate) fn for_lines(path: String, first: NonZeroU64, lines: NonZeroU64) -> Self {
        Self {
            action: ReadAction::File,
            ignore_case: false,
            limit: Some(lines),
            offset: Some(first),
            path: Some(path),
            query: None,
            side: None,
            validation_error: None,
        }
        .validated()
    }

    /// Returns these arguments with `path` in place of their own,
    /// validated anew, such as an absolute path resolved against the
    /// repository root.
    pub(crate) fn with_path(&self, path: Option<String>) -> Self {
        Self {
            path,
            ..self.clone()
        }
        .validated()
    }

    /// Records why the action rejects these arguments, if it does.
    fn validated(mut self) -> Self {
        let path_error = self
            .path
            .as_deref()
            .is_some_and(|path| validate_repository_path(path).is_err())
            .then_some(INVALID_READ_PATH);
        let without_search_options = !self.ignore_case;
        self.validation_error = path_error.or(match self.action {
            ReadAction::Diff
                if self.limit.is_none()
                    && self.offset.is_none()
                    && self.query.is_none()
                    && self.side.is_none()
                    && without_search_options =>
            {
                None
            }
            ReadAction::File
                if self.path.is_some()
                    && self.query.is_none()
                    && self.side.is_none()
                    && without_search_options =>
            {
                None
            }
            ReadAction::List
                if self.offset.is_none()
                    && self.query.is_none()
                    && self.side.is_none()
                    && without_search_options =>
            {
                None
            }
            ReadAction::Search
                if self.query.is_some() && self.offset.is_none() && self.side.is_none() =>
            {
                None
            }
            ReadAction::Show
                if self.path.is_some()
                    && self.side.is_some()
                    && self.query.is_none()
                    && without_search_options =>
            {
                None
            }
            ReadAction::Diff => Some("diff accepts only an optional path"),
            ReadAction::File => Some("file requires a path and accepts only offset and limit"),
            ReadAction::List => Some("list accepts only an optional path and limit"),
            ReadAction::Search => Some(
                "search requires a query and accepts only an optional path, limit, and ignore_case",
            ),
            ReadAction::Show => {
                Some("show requires a path and side and accepts only offset and limit")
            }
        });

        self
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgumentsWire {
    #[serde(default)]
    action: ReadAction,
    #[serde(default)]
    ignore_case: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_optional_positive_integer")]
    limit: Option<NonZeroU64>,
    #[serde(default, deserialize_with = "deserialize_optional_positive_integer")]
    offset: Option<NonZeroU64>,
    #[serde(default, deserialize_with = "deserialize_optional_bounded_path")]
    path: Option<String>,
    #[serde(default, deserialize_with = "deserialize_optional_query")]
    query: Option<String>,
    side: Option<ReadSide>,
}

impl<'de> Deserialize<'de> for ReadArguments {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let arguments = ReadArgumentsWire::deserialize(deserializer)?;

        Ok(Self {
            action: arguments.action,
            ignore_case: arguments.ignore_case.unwrap_or_default(),
            limit: arguments.limit,
            offset: arguments.offset,
            path: arguments.path,
            query: arguments.query,
            side: arguments.side,
            validation_error: None,
        }
        .validated())
    }
}

/// Read-only operation selected within the built-in `read` tool.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReadAction {
    /// Host-bound review diff.
    Diff,
    /// Current worktree file content; also decoded from `read`, which some
    /// models send for it.
    #[default]
    #[serde(alias = "read")]
    File,
    /// Repository path discovery.
    List,
    /// Literal repository text search.
    Search,
    /// File content from the base or `HEAD` revision.
    Show,
}

impl ReadAction {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Diff => "diff",
            Self::File => "file",
            Self::List => "list",
            Self::Search => "search",
            Self::Show => "show",
        }
    }
}

/// Revision side available to the `show` read action.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ReadSide {
    /// Host-selected comparison commit, fixed for the turn.
    Base,
    /// Current `HEAD` commit.
    Head,
}

/// Validated arguments for the native `write` function.
///
/// `path` names exactly one repository-relative text file and `patch` is a
/// unified diff that creates or updates that same file. A `path` left out
/// or `null` is taken from the patch's file headers when they name one (see
/// the `write` tool for the patch forms it accepts).
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct WriteArguments {
    patch: String,
    path: String,
}

impl WriteArguments {
    /// Returns the unified diff supplied by the model.
    pub fn patch(&self) -> &str {
        &self.patch
    }

    /// Returns the repository-relative path to write.
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// Wire form of [`WriteArguments`], whose `path` may be left out for the
/// patch headers to name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgumentsWire {
    #[serde(deserialize_with = "deserialize_bounded_patch")]
    patch: String,
    #[serde(default)]
    path: Option<String>,
}

impl<'de> Deserialize<'de> for WriteArguments {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let WriteArgumentsWire { patch, path } = WriteArgumentsWire::deserialize(deserializer)?;
        let path = match path {
            Some(path) => path,
            None => write::header_target(&patch)
                .ok_or_else(|| {
                    de::Error::custom(
                        "missing field `path`, and the patch has no `+++` header naming the file",
                    )
                })?
                .to_string(),
        };
        validate_repository_path(&path).map_err(de::Error::custom)?;

        Ok(Self { patch, path })
    }
}

/// Whether `value` is its type's default, which serialized records leave
/// out.
pub(crate) fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    value == &T::default()
}

fn deserialize_bounded_patch<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let patch = String::deserialize(deserializer)?;
    if patch.is_empty() {
        return Err(de::Error::custom("patch must not be empty"));
    }
    if patch.len() > MAX_PATCH_BYTES {
        return Err(de::Error::custom("patch exceeds the byte limit"));
    }

    Ok(patch)
}

/// Accepts a positive integer as a JSON number or as a string holding a
/// canonical decimal integer, which some models (for example `qwen3.8-max`)
/// send for line offsets and limits. Strings with signs, whitespace, leading
/// zeros, fractions, or exponents are rejected.
fn deserialize_optional_positive_integer<'de, D>(
    deserializer: D,
) -> Result<Option<NonZeroU64>, D::Error>
where
    D: Deserializer<'de>,
{
    let integer = match Option::<IntegerArgument>::deserialize(deserializer)? {
        None => return Ok(None),
        Some(IntegerArgument::Number(number)) => parse_positive_json_integer(&number.to_string()),
        Some(IntegerArgument::Text(text)) => {
            if !is_canonical_decimal_integer(&text) {
                return Err(de::Error::custom(
                    "integer string must contain only decimal digits without leading zeros",
                ));
            }

            text.parse::<u64>().ok()
        }
    };

    integer
        .and_then(NonZeroU64::new)
        .map(Some)
        .ok_or_else(|| de::Error::custom("number must be an integer from 1 through u64::MAX"))
}

/// Integer tool argument sent either as a JSON number or as a string.
#[derive(Deserialize)]
#[serde(untagged)]
enum IntegerArgument {
    Number(Number),
    Text(String),
}

/// Bounds a read path before it can be echoed in corrective feedback; other
/// unsafe paths are retained for that feedback.
fn deserialize_optional_bounded_path<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    let path = Option::<String>::deserialize(deserializer)?;
    if path
        .as_ref()
        .is_some_and(|path| path.len() > MAX_PATH_BYTES)
    {
        return Err(de::Error::custom("path exceeds the byte limit"));
    }

    Ok(path)
}

fn deserialize_optional_query<'de, D>(deserializer: D) -> Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer)?
        .map(validate_query)
        .transpose()
        .map_err(de::Error::custom)
}

fn validate_query(query: String) -> Result<String, &'static str> {
    if query.is_empty() {
        return Err("query must not be empty");
    }
    if query.len() > MAX_QUERY_BYTES {
        return Err("query exceeds the byte limit");
    }
    if query.contains('\0') {
        return Err("query must not contain NUL");
    }

    Ok(query)
}

/// Returns whether `text` is `0` or a digit string without leading zeros.
fn is_canonical_decimal_integer(text: &str) -> bool {
    !text.is_empty()
        && text.bytes().all(|byte| byte.is_ascii_digit())
        && (text == "0" || !text.starts_with('0'))
}

fn parse_positive_json_integer(number: &str) -> Option<u64> {
    let (mantissa, exponent) = match number.split_once(['e', 'E']) {
        Some((mantissa, exponent)) => (mantissa, exponent.parse::<i64>().ok()?),
        None => (number, 0),
    };
    if mantissa.starts_with('-') {
        return None;
    }
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits = String::with_capacity(whole.len() + fraction.len());
    digits.push_str(whole);
    digits.push_str(fraction);
    let scale = exponent.checked_sub(i64::try_from(fraction.len()).ok()?)?;
    let appended_zeros = if scale < 0 {
        let removed_digits = usize::try_from(scale.unsigned_abs()).ok()?;
        if removed_digits >= digits.len()
            || !digits[digits.len() - removed_digits..]
                .bytes()
                .all(|digit| digit == b'0')
        {
            return None;
        }
        digits.truncate(digits.len() - removed_digits);

        0
    } else {
        usize::try_from(scale).ok()?
    };
    let digits = digits.trim_start_matches('0');
    if digits.is_empty() || digits.len().checked_add(appended_zeros)? > 20 {
        return None;
    }
    let value = digits.parse::<u64>().ok()?;

    (0..appended_zeros).try_fold(value, |value, _| value.checked_mul(10))
}

fn validate_repository_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() {
        return Err("path must not be empty");
    }
    if path.len() > MAX_PATH_BYTES {
        return Err("path exceeds the byte limit");
    }
    if path.starts_with('/') || path.contains('\\') {
        return Err("path must be repository-relative");
    }
    if path.contains('\0') {
        return Err("path must not contain NUL");
    }
    if path
        .split('/')
        .any(|component| component.is_empty() || matches!(component, "." | ".."))
    {
        return Err(
            "path must not contain empty, current-directory, or parent-directory components",
        );
    }
    if path
        .split('/')
        .any(|component| component.eq_ignore_ascii_case(".git"))
    {
        return Err("path must not access Git administrative state");
    }

    Ok(())
}

#[cfg(test)]
#[path = "tool_test.rs"]
mod tests;
