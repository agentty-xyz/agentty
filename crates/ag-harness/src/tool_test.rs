//! Tool call decoding, `bash`, `read`, and `write` definitions, and argument
//! validation tests.

use std::sync::Arc;
use std::time::Duration;

use jsonschema::Validator;
use serde_json::{Value, json};

use super::{
    ArgumentRepair, Builtin, MAX_IGNORED_ARGUMENT_BYTES, MAX_PATCH_BYTES, MAX_PATH_BYTES,
    MAX_QUERY_BYTES, MAX_TOOL_CALL_ID_BYTES, READ_DESCRIPTION, ReadAction, ReadArguments, ReadSide,
    ToolArguments, ToolCall, ToolCallArguments, ToolDefinition, ToolDefinitionError,
    WriteArguments,
};
use crate::bash::{
    BashConfig, BashExecutor, BashProcess, CommandCleanupScope, Enforcement, ExecutionError,
    UnsandboxedExecutor,
};
use crate::{ComparisonBase, model};

/// Fixture constructors for calls built from typed arguments, replayed in
/// their canonical form.
impl ToolCall {
    pub(crate) fn read(
        id: String,
        arguments: ReadArguments,
        reasoning_content: Option<String>,
    ) -> Self {
        Self {
            sent: serde_json::to_string(&arguments).ok(),
            arguments: ToolArguments::Read(arguments),
            assistant_text: None,
            id,
            reasoning_content,
            reasoning_details: None,
            repairs: Vec::new(),
            thought_signature: None,
        }
    }

    pub(crate) fn write(
        id: String,
        arguments: WriteArguments,
        reasoning_content: Option<String>,
    ) -> Self {
        Self {
            sent: serde_json::to_string(&arguments).ok(),
            arguments: ToolArguments::Write(arguments),
            assistant_text: None,
            id,
            reasoning_content,
            reasoning_details: None,
            repairs: Vec::new(),
            thought_signature: None,
        }
    }
}

#[test]
fn every_built_in_is_named_by_its_advertised_name() {
    // Arrange
    let names = ["read", "write", "bash"];

    // Act
    let builtins = names.map(Builtin::named);

    // Assert
    assert_eq!(builtins, Builtin::ALL.map(Some));
    for builtin in Builtin::ALL {
        assert_eq!(Builtin::named(builtin.name()), Some(builtin));
    }
    assert_eq!(Builtin::named("fetch"), None);
}

#[test]
fn tool_call_from_json_rejects_blank_and_oversized_identifiers() {
    // Arrange
    let identifiers = [
        String::new(),
        " \t\n".to_string(),
        "x".repeat(MAX_TOOL_CALL_ID_BYTES + 1),
        "é".repeat(MAX_TOOL_CALL_ID_BYTES / 2 + 1),
    ];

    // Act
    let results =
        identifiers.map(|id| ToolCall::from_json(id, "read", r#"{"path":"name.txt"}"#, None));

    // Assert
    for result in results {
        let error = result.expect_err("invalid identifier must be rejected");
        assert!(matches!(error, model::ModelError::InvalidToolCallId));
        assert_eq!(error.error_type(), model::ModelErrorType::InvalidToolCall);
        assert_eq!(error.http_status(), None);
        assert_eq!(
            error.to_string(),
            "model returned a blank or oversized tool call identifier"
        );
    }
}

#[test]
fn tool_call_from_json_preserves_identifiers_within_the_byte_limit() {
    // Arrange
    let identifiers = [
        "x".to_string(),
        " provider-id ".to_string(),
        "x".repeat(MAX_TOOL_CALL_ID_BYTES),
        "é".repeat(MAX_TOOL_CALL_ID_BYTES / 2),
    ];

    // Act
    let calls = identifiers.clone().map(|id| {
        ToolCall::from_json(id, "read", r#"{"path":"name.txt"}"#, None)
            .expect("valid identifier must be accepted")
    });

    // Assert
    for (call, expected_id) in calls.iter().zip(identifiers) {
        assert_eq!(call.id(), expected_id);
    }
}

#[test]
fn tool_call_from_json_preserves_read_and_write_payloads() {
    // Arrange
    let inputs = [
        (
            "read",
            r#"{"path":"Cargo.toml"}"#,
            Some("reasoning".to_string()),
        ),
        ("write", r#"{"path":"name.txt","patch":"patch"}"#, None),
    ];

    // Act
    let calls = inputs.clone().map(|(name, arguments, reasoning)| {
        ToolCall::from_json("call-id".to_string(), name, arguments, reasoning)
            .expect("valid built-in call should decode")
    });

    // Assert
    for (call, (name, arguments, reasoning)) in calls.iter().zip(inputs) {
        assert_eq!(call.id(), "call-id");
        assert_eq!(call.name(), name);
        assert_eq!(call.reasoning_content(), reasoning.as_deref());
        assert_eq!(
            serde_json::from_str::<Value>(&call.arguments_json().expect("arguments encode"))
                .expect("encoded arguments are JSON"),
            serde_json::from_str::<Value>(arguments).expect("fixture is JSON")
        );
    }
}

#[test]
fn tool_call_from_json_rejects_empty_names_and_keeps_malformed_arguments() {
    // Arrange
    let inputs = [
        ("", "{}"),
        ("read", "{"),
        ("read", r#"{"path":"name.txt","limit":0}"#),
        ("write", r#"{"path":"../secret","patch":"patch"}"#),
        ("write", r#"{"path":"name.txt","patch":""}"#),
        (
            "write",
            r#"{"path":"name.txt","patch":"patch","extra":true}"#,
        ),
        ("bash", r#"{"command":"true","cwd":"/"}"#),
    ];

    // Act
    let results = inputs
        .map(|(name, arguments)| ToolCall::from_json("call-id".to_string(), name, arguments, None));

    // Assert
    assert!(matches!(
        results[0],
        Err(model::ModelError::UnsupportedToolName { .. })
    ));
    for (result, (name, raw)) in results[1..].iter().zip(&inputs[1..]) {
        let call = result.as_ref().expect("malformed call is kept");
        let malformed = call.malformed_arguments().expect("malformed arguments");
        assert_eq!((call.name(), malformed.raw()), (*name, *raw));
        assert_eq!(malformed.name(), *name);
        assert_eq!(call.arguments_json().expect("raw"), *raw);
        assert!(call.read_arguments().is_none() && call.write_arguments().is_none());
    }
}

#[test]
fn tool_call_from_json_bounds_arguments_and_reasoning() {
    // Arrange
    let oversized = "x".repeat(ag_router::RESPONSE_CONTENT_LIMIT_BYTES + 1);
    let inputs = [
        (oversized.as_str(), None),
        (r#"{"path":"name.txt"}"#, Some(oversized.clone())),
    ];

    // Act
    let results = inputs.map(|(arguments, reasoning)| {
        ToolCall::from_json("call-id".to_string(), "read", arguments, reasoning)
    });

    // Assert
    assert!(
        results
            .iter()
            .all(|result| matches!(result, Err(model::ModelError::ResponseContentTooLarge)))
    );
}

#[test]
fn reasoning_details_are_kept_whole_or_rejected_when_oversized() {
    // Arrange
    let call = || {
        ToolCall::from_json("call-id".to_string(), "read", r#"{"path":"a.txt"}"#, None)
            .expect("valid call")
    };
    let details = |value: Value| {
        ag_router::ReasoningDetails::new("openrouter", "google/gemini-3-flash", "0a1b2c", value)
    };
    // The text is under the content limit, but the array as JSON is not.
    let text = "x".repeat(ag_router::RESPONSE_CONTENT_LIMIT_BYTES - 1);
    let bounded = details(json!([{"type": "reasoning.encrypted", "data": "enc"}]));

    // Act
    let oversized = call().with_reasoning_details(Some(details(json!([text]))));
    let kept = call().with_reasoning_details(Some(bounded.clone()));
    let empty = call().with_reasoning_details(Some(details(json!([]))));

    // Assert
    assert!(matches!(
        oversized,
        Err(model::ModelError::ResponseContentTooLarge)
    ));
    assert_eq!(
        kept.expect("bounded reasoning state").reasoning_details(),
        Some(&bounded)
    );
    assert_eq!(
        empty.expect("empty reasoning state").reasoning_details(),
        None
    );
}

#[test]
fn tool_call_from_json_retains_correctable_read_action_errors() {
    // Arrange
    let arguments = r#"{"action":"search"}"#;

    // Act
    let call = ToolCall::from_json("call-id".to_string(), "read", arguments, None)
        .expect("structurally valid action should reach tool feedback");

    // Assert
    assert_eq!(
        call.read_arguments()
            .and_then(ReadArguments::validation_error),
        Some("search requires a query and accepts only an optional path, limit, and ignore_case")
    );
}

#[test]
fn read_definition_requires_an_action_and_describes_every_field() {
    // Arrange
    let definitions = [
        ToolDefinition::read(),
        ToolDefinition::read_with_comparison_base(None),
    ];

    // Act
    let schemas = definitions.map(|definition| definition.parameters().clone());

    // Assert
    for schema in schemas {
        assert_eq!(schema["required"], json!(["action"]));
        let properties = schema["properties"].as_object().expect("properties");
        assert!(properties.contains_key("ignore_case"));
        for (name, property) in properties {
            assert!(
                property["description"]
                    .as_str()
                    .is_some_and(|description| !description.is_empty()),
                "{name} has no description"
            );
        }
        let validator = Validator::new(&schema).expect("read argument schema should compile");
        assert!(!validator.is_valid(&json!({ "path": "Cargo.toml" })));
        assert!(validator.is_valid(&json!({
            "action": "search",
            "query": "needle",
            "ignore_case": true
        })));
    }
}

#[test]
fn read_definition_accepts_absolute_paths_for_runtime_resolution() {
    // Arrange
    let definition = ToolDefinition::read();
    let validator =
        Validator::new(definition.parameters()).expect("read argument schema should compile");

    // Act
    let valid = ["/", "/repo/src/lib.rs"]
        .map(|path| validator.is_valid(&json!({ "action": "file", "path": path })));
    let arguments =
        serde_json::from_value::<ReadArguments>(json!({ "action": "list", "path": "/repo/src" }))
            .expect("an absolute path should decode");

    // Assert
    assert_eq!(valid, [true, true]);
    assert_eq!(arguments.path_filter(), Some("/repo/src"));
}

#[test]
fn read_arguments_decode_the_action_read_as_file() {
    // Arrange
    let value = json!({ "action": "read", "path": "src/lib.rs" });

    // Act
    let arguments =
        serde_json::from_value::<ReadArguments>(value).expect("action read should decode");

    // Assert
    assert_eq!(arguments.action(), ReadAction::File);
    assert_eq!(arguments.validation_error(), None);
    assert_eq!(
        serde_json::to_value(&arguments).expect("arguments should encode"),
        json!({ "path": "src/lib.rs" })
    );
}

#[test]
fn read_arguments_accept_ignore_case_only_for_search() {
    // Arrange
    let accepted = [
        json!({ "action": "search", "query": "needle", "ignore_case": true }),
        json!({ "action": "search", "query": "needle", "ignore_case": false }),
        json!({ "action": "search", "query": "needle", "ignore_case": null }),
        json!({ "action": "file", "path": "a.rs", "ignore_case": false }),
    ];
    let rejected = [
        json!({ "action": "file", "path": "a.rs", "ignore_case": true }),
        json!({ "action": "list", "ignore_case": true }),
        json!({ "action": "diff", "ignore_case": true }),
        json!({ "action": "show", "path": "a.rs", "side": "head", "ignore_case": true }),
    ];
    let decode = |value: &Value| {
        serde_json::from_value::<ReadArguments>(value.clone()).expect("arguments should decode")
    };

    // Act
    let accepted = accepted.iter().map(decode).collect::<Vec<_>>();
    let rejected = rejected.iter().map(decode).collect::<Vec<_>>();

    // Assert
    assert_eq!(
        accepted
            .iter()
            .map(ReadArguments::ignore_case)
            .collect::<Vec<_>>(),
        [true, false, false, false]
    );
    assert!(
        accepted
            .iter()
            .all(|arguments| arguments.validation_error().is_none())
    );
    assert!(
        rejected
            .iter()
            .all(|arguments| arguments.validation_error().is_some())
    );
    assert_eq!(
        serde_json::to_value(&accepted[0]).expect("arguments should encode"),
        json!({ "action": "search", "ignore_case": true, "query": "needle" })
    );
    assert_eq!(
        serde_json::to_value(&accepted[1]).expect("arguments should encode"),
        json!({ "action": "search", "query": "needle" })
    );
}

#[test]
fn read_arguments_revalidate_a_replaced_path() {
    // Arrange
    let file = serde_json::from_value::<ReadArguments>(json!({ "path": "/repo/a.rs", "limit": 3 }))
        .expect("file arguments should decode");
    let list = serde_json::from_value::<ReadArguments>(json!({ "action": "list", "path": "/" }))
        .expect("list arguments should decode");

    // Act
    let relative = file.with_path(Some("a.rs".to_string()));
    let escaping = file.with_path(Some("../a.rs".to_string()));
    let missing = file.with_path(None);
    let root = list.with_path(None);

    // Assert
    assert!(file.validation_error().is_some());
    assert_eq!(relative.path(), "a.rs");
    assert_eq!(relative.limit(), Some(3));
    assert_eq!(relative.validation_error(), None);
    assert!(escaping.validation_error().is_some());
    assert!(missing.validation_error().is_some());
    assert_eq!(root.path_filter(), None);
    assert_eq!(root.validation_error(), None);
}

#[test]
fn read_definition_exposes_native_function_contract() {
    // Arrange and Act
    let definition = ToolDefinition::read();
    let validator =
        Validator::new(definition.parameters()).expect("read argument schema should compile");

    // Assert
    assert_eq!(definition.name(), "read");
    assert_eq!(definition.description(), READ_DESCRIPTION);
    assert!(validator.is_valid(&json!({ "action": "file", "path": "Cargo.toml" })));
    assert!(validator.is_valid(&json!({
        "action": "file",
        "path": "crates/ag-harness/src/lib.rs",
        "offset": 1,
        "limit": 12
    })));
    assert!(validator.is_valid(&json!({
        "action": "file",
        "path": "Cargo.toml",
        "offset": u64::MAX,
        "limit": u64::MAX
    })));
    assert!(validator.is_valid(&json!({
        "action": "file",
        "path": "Cargo.toml",
        "offset": 1.0,
        "limit": 1e0
    })));
    // Optional fields are declared without `null`, which the decoder still
    // reads as a field left out.
    for field in ["path", "query", "ignore_case", "side", "offset", "limit"] {
        assert!(!validator.is_valid(&json!({ "action": "diff", field: null })));
    }
}

#[test]
fn read_definition_rejects_invalid_arguments() {
    // Arrange
    let definition = ToolDefinition::read();
    let validator = Validator::new(definition.validation_parameters())
        .expect("read argument schema should compile");
    let offset_above_maximum = serde_json::from_str(
        r#"{"action":"file","path":"Cargo.toml","offset":18446744073709551616}"#,
    )
    .expect("out-of-range offset fixture should be valid JSON");
    let limit_above_maximum = serde_json::from_str(
        r#"{"action":"file","path":"Cargo.toml","limit":18446744073709551616}"#,
    )
    .expect("out-of-range limit fixture should be valid JSON");
    let invalid_arguments = [
        json!({ "path": "Cargo.toml" }),
        json!({ "action": "file", "path": "" }),
        json!({ "action": "file", "path": "C:\\Cargo.toml" }),
        json!({ "action": "file", "path": ".git/config" }),
        json!({ "action": "file", "path": "/repo/.git/config" }),
        json!({ "action": "file", "path": "nested/.GIT/index" }),
        json!({ "action": "file", "path": "Cargo\0.toml" }),
        json!({ "action": "search", "query": "needle\0suffix" }),
        json!({ "action": "file", "path": "Cargo.toml", "offset": 0 }),
        json!({ "action": "file", "path": "Cargo.toml", "limit": 0 }),
        json!({ "action": "file", "path": "Cargo.toml", "unexpected": true }),
        json!({ "action": "file", "path": "Cargo.toml", "offset": "500" }),
        offset_above_maximum,
        limit_above_maximum,
    ];

    // Act
    let results = invalid_arguments.map(|arguments| validator.is_valid(&arguments));

    // Assert
    assert!(results.into_iter().all(|is_valid| !is_valid));
}

#[test]
fn read_arguments_decode_every_closed_inspection_action() {
    // Arrange
    let values = [
        json!({ "action": "file", "path": "src/lib.rs" }),
        json!({ "action": "list", "path": "src", "limit": 10 }),
        json!({ "action": "search", "query": "Harness", "limit": 5 }),
        json!({ "action": "diff" }),
        json!({
            "action": "show",
            "side": "base",
            "path": "src/lib.rs",
            "offset": 2
        }),
    ];

    // Act
    let arguments = values.map(|value| {
        serde_json::from_value::<ReadArguments>(value).expect("closed read action should decode")
    });

    // Assert
    assert_eq!(arguments[0].action(), ReadAction::File);
    assert_eq!(arguments[1].action(), ReadAction::List);
    assert_eq!(arguments[2].action(), ReadAction::Search);
    assert_eq!(arguments[3].action(), ReadAction::Diff);
    assert_eq!(arguments[4].action(), ReadAction::Show);
    assert_eq!(arguments[2].query(), Some("Harness"));
    assert_eq!(arguments[0].query(), None);
    assert_eq!(arguments[3].path_filter(), None);
    assert_eq!(arguments[4].side(), Some(ReadSide::Base));
    assert_eq!(arguments[0].side(), None);
    assert!(
        arguments
            .iter()
            .all(|arguments| arguments.validation_error().is_none())
    );
}

#[test]
fn read_actions_have_stable_names() {
    // Arrange
    let actions = [
        ReadAction::Diff,
        ReadAction::File,
        ReadAction::List,
        ReadAction::Search,
        ReadAction::Show,
    ];

    // Act
    let names = actions.map(ReadAction::as_str);

    // Assert
    assert_eq!(names, ["diff", "file", "list", "search", "show"]);
}

#[test]
fn read_arguments_retain_schema_valid_action_rejections() {
    // Arrange
    let values = [
        json!({ "action": "file" }),
        json!({ "action": "list", "offset": 1 }),
        json!({ "action": "list", "ignore_case": true }),
        json!({ "action": "search" }),
        json!({ "action": "show", "side": "base" }),
        json!({ "action": "diff", "query": "unexpected" }),
    ];
    let definition = ToolDefinition::read();
    let validator =
        Validator::new(definition.parameters()).expect("read argument schema should compile");

    // Act
    let arguments = values
        .iter()
        .cloned()
        .map(serde_json::from_value::<ReadArguments>)
        .collect::<Result<Vec<_>, _>>()
        .expect("schema-valid arguments should decode for a correctable rejection");

    // Assert
    assert!(values.iter().all(|value| validator.is_valid(value)));
    assert!(
        arguments
            .iter()
            .all(|arguments| arguments.validation_error().is_some())
    );
}

#[test]
fn read_arguments_reject_schema_invalid_input() {
    // Arrange
    let values = [
        json!({ "action": "search", "query": "" }),
        json!({ "action": "search", "query": "needle\0suffix" }),
        json!({ "action": "search", "query": "x".repeat(MAX_QUERY_BYTES + 1) }),
        json!({ "action": "show", "side": "other", "path": "src/lib.rs" }),
        json!({ "action": "unknown" }),
    ];
    let definition = ToolDefinition::read();
    let validator = Validator::new(definition.validation_parameters())
        .expect("read argument schema should compile");

    // Act
    let errors = values
        .iter()
        .cloned()
        .map(serde_json::from_value::<ReadArguments>)
        .collect::<Vec<_>>();

    // Assert
    assert!(values.iter().all(|value| !validator.is_valid(value)));
    assert!(errors.into_iter().all(|result| result.is_err()));
}

#[test]
fn write_definition_exposes_native_function_contract() {
    // Arrange and Act
    let definition = ToolDefinition::write();
    let validator =
        Validator::new(definition.parameters()).expect("write argument schema should compile");

    // Assert
    assert_eq!(definition.name(), "write");
    assert_eq!(
        definition.description(),
        concat!(
            "Apply one unified diff to one repository-relative text file. Hunk line counts are ",
            "taken from the hunk body. Copy context and removed lines exactly: a hunk that does ",
            "not match at its `@@` line applies only where it matches exactly one place, so add ",
            "context when lines repeat. A hunk with only `+` lines needs a `-N,0` header to ",
            "insert after line N. To create an empty file, send only `--- /dev/null` and ",
            "`+++ b/<path>` headers. An applied write returns `current`: the changed lines and ",
            "their context as they are now, so the file need not be read again."
        )
    );
    assert!(validator.is_valid(&json!({
        "path": "src/lib.rs",
        "patch": "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-old\n+new\n"
    })));
}

#[test]
fn bash_definition_states_exactly_the_executor_enforcement() {
    // Arrange
    let limits = " Output and duration are bounded; long output keeps each stream's start and \
                  end. Applied writes are not rolled back.";
    let git = " Git metadata is read-only: `git status`, `git diff`, and `git log` work, but \
               staging, committing, stashing, and creating or switching branches fail. Do not \
               retry them; the host commits your changes after the turn. Hook runners that stash \
               the work tree fail the same way; pass explicit files (e.g. `--files <paths>`).";

    // Act
    let unsandboxed = ToolDefinition::bash(Enforcement::None);
    let file_system = ToolDefinition::bash(Enforcement::FileSystem);
    let full = ToolDefinition::bash(Enforcement::FileSystemAndNetwork);

    // Assert
    assert_eq!(
        unsandboxed.description(),
        format!(
            "Run Bash on the host without a sandbox: commands have the host process's own file \
             and network access.{limits}"
        )
    );
    assert_eq!(
        file_system.description(),
        format!(
            "Run Bash in a host filesystem sandbox: workspace reads are allowed, writes need host \
             grants, and network access is unrestricted.{git}{limits}"
        )
    );
    assert_eq!(
        full.description(),
        format!(
            "Run Bash in the host sandbox: workspace reads are allowed, writes need host grants, \
             and network access is denied.{git}{limits}"
        )
    );
    assert!(
        [&unsandboxed, &file_system, &full]
            .iter()
            .all(|definition| definition.name() == "bash"
                && definition.parameters() == full.parameters())
    );
}

#[test]
fn bash_offers_an_outside_sandbox_reason_only_where_requests_are_honoured() {
    // Arrange
    let isolating = || {
        BashConfig::for_executor(
            Arc::new(IsolatingExecutor),
            "/bin/bash".into(),
            "revision".into(),
            Duration::from_secs(1),
            1024,
        )
        .expect("configuration")
    };
    let unenforced = BashConfig::for_executor(
        Arc::new(UnsandboxedExecutor::without_isolation()),
        "/bin/bash".into(),
        "revision".into(),
        Duration::from_secs(1),
        1024,
    )
    .expect("configuration")
    .with_unsandboxed_requests();

    // Act
    let granted = ToolDefinition::bash_for(&isolating().with_unsandboxed_requests());
    let plain = ToolDefinition::bash_for(&isolating());
    let unenforced = ToolDefinition::bash_for(&unenforced);

    // Assert
    let description = "Why the command must run outside the sandbox, shown to the user. Omit it \
                       for commands that work inside the sandbox.";
    assert_eq!(
        granted.parameters()["properties"]["outside_sandbox_reason"],
        json!({ "type": "string", "description": description })
    );
    assert_eq!(
        granted.validation_parameters()["properties"]["outside_sandbox_reason"],
        json!({
            "type": "string",
            "minLength": 1,
            "maxLength": 1000,
            "description": description
        })
    );
    assert_eq!(granted.parameters()["required"], json!(["command"]));
    assert_eq!(
        granted.description(),
        format!(
            "{} If the sandbox blocks a command that genuinely needs to run outside it, call \
             `bash` again with the same command and `outside_sandbox_reason`. The command then \
             runs outside the sandbox, with the user's full access, only if the user approves.",
            plain.description()
        )
    );
    // Without the grant, or with an executor that isolates nothing, the
    // definition stays the plain one.
    assert_eq!(
        plain,
        ToolDefinition::bash(Enforcement::FileSystemAndNetwork)
    );
    assert_eq!(unenforced, ToolDefinition::bash(Enforcement::None));
}

/// A host executor that claims full isolation; definitions never run it.
struct IsolatingExecutor;

impl BashExecutor for IsolatingExecutor {
    fn identity(&self) -> &'static str {
        "isolating"
    }

    fn enforcement(&self) -> Enforcement {
        Enforcement::FileSystemAndNetwork
    }

    fn cleanup_scope(&self) -> CommandCleanupScope {
        CommandCleanupScope::ProcessGroupBestEffort
    }

    fn bind(&self) -> Result<Box<dyn BashProcess>, ExecutionError> {
        Err(ExecutionError::Unsupported)
    }
}

#[test]
fn write_definition_and_arguments_reject_invalid_input() {
    // Arrange
    let definition = ToolDefinition::write();
    let validator = Validator::new(definition.validation_parameters())
        .expect("write argument schema should compile");
    let values = [
        json!({}),
        json!({ "path": "src/lib.rs" }),
        json!({ "path": "src/lib.rs", "patch": "" }),
        json!({ "path": "../lib.rs", "patch": "patch" }),
        json!({ "path": ".git/config", "patch": "patch" }),
        json!({ "path": "nested/.GIT/index", "patch": "patch" }),
        json!({ "path": "src/lib.rs", "patch": "patch", "extra": true }),
        json!({ "path": "a".repeat(MAX_PATH_BYTES + 1), "patch": "patch" }),
        json!({ "path": "src/lib.rs", "patch": "x".repeat(MAX_PATCH_BYTES + 1) }),
    ];

    // Act
    let schema_results = values.clone().map(|value| validator.is_valid(&value));
    let decode_results = values.map(serde_json::from_value::<WriteArguments>);

    // Assert
    assert!(schema_results.into_iter().all(|valid| !valid));
    assert!(decode_results.into_iter().all(|result| result.is_err()));
}

#[test]
fn write_arguments_take_a_missing_path_from_the_patch_headers() {
    // Arrange
    let patch = "--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1 +1 @@\n-a\n+b\n";
    let inferred = [
        json!({ "patch": patch }),
        json!({ "patch": patch, "path": null }),
    ];
    let rejected = [
        json!({ "patch": "--- a/../lib.rs\n+++ b/../lib.rs\n@@ -1 +1 @@\n-a\n+b\n" }),
        json!({ "patch": "@@ -1 +1 @@\n-a\n+b\n" }),
    ];

    // Act
    let inferred = inferred.map(serde_json::from_value::<WriteArguments>);
    let rejected = rejected.map(serde_json::from_value::<WriteArguments>);

    // Assert
    for arguments in inferred {
        assert_eq!(arguments.expect("path from headers").path(), "src/lib.rs");
    }
    assert!(
        rejected[0]
            .as_ref()
            .expect_err("an unsafe header path is rejected")
            .to_string()
            .contains("parent-directory components")
    );
    assert!(
        rejected[1]
            .as_ref()
            .expect_err("no header names a path")
            .to_string()
            .contains("missing field `path`")
    );
}

#[test]
fn tool_call_from_json_decodes_arguments_sent_as_a_json_string() {
    // Arrange
    let encoded = serde_json::to_string(r#"{"path":"a.rs"}"#).expect("encode");
    let encoded_invalid = serde_json::to_string(r#"{"path":"a.rs","extra":1}"#).expect("encode");
    let plain_string = serde_json::to_string("a.rs").expect("encode");

    // Act
    let call = ToolCall::from_json("call-id".to_string(), "read", &encoded, None).expect("call");
    let invalid =
        ToolCall::from_json("call-id".to_string(), "read", &encoded_invalid, None).expect("call");
    let plain =
        ToolCall::from_json("call-id".to_string(), "read", &plain_string, None).expect("call");

    // Assert
    assert_eq!(
        call.read_arguments().expect("read arguments").path(),
        "a.rs"
    );
    assert_eq!(
        call.arguments_json().expect("arguments"),
        r#"{"path":"a.rs"}"#
    );
    let malformed = invalid.malformed_arguments().expect("malformed arguments");
    assert_eq!(malformed.raw(), encoded_invalid);
    assert!(malformed.reason().contains("unknown field `extra`"));
    let malformed = plain.malformed_arguments().expect("malformed arguments");
    assert!(malformed.reason().contains("invalid type: string"));
}

#[test]
fn tool_call_exposes_matching_typed_arguments_and_serialization() {
    // Arrange
    let read_arguments = serde_json::from_value(json!({
        "action": "file",
        "path": "Cargo.toml"
    }))
    .expect("read arguments should decode");
    let write_arguments = serde_json::from_value(json!({
        "path": "src/lib.rs",
        "patch": "patch"
    }))
    .expect("write arguments should decode");
    let read = ToolCall::read(
        "read-id".to_string(),
        read_arguments,
        Some("secret".to_string()),
    );
    let write = ToolCall::write("write-id".to_string(), write_arguments, None);

    // Act
    let read_json = read.arguments_json().expect("read arguments should encode");
    let write_json = write
        .arguments_json()
        .expect("write arguments should encode");

    // Assert
    assert!(read.read_arguments().is_some());
    assert!(read.write_arguments().is_none());
    assert!(write.read_arguments().is_none());
    assert_eq!(read.name(), "read");
    assert_eq!(write.name(), "write");
    let write_arguments = write
        .write_arguments()
        .expect("write arguments should be exposed");
    assert_eq!(write_arguments.path(), "src/lib.rs");
    assert_eq!(write_arguments.patch(), "patch");
    assert_eq!(read_json, r#"{"path":"Cargo.toml"}"#);
    assert_eq!(write_json, r#"{"patch":"patch","path":"src/lib.rs"}"#);
    assert_eq!(read.reasoning_content(), Some("secret"));
    assert!(format!("{read:?}").contains("[REDACTED]"));
    assert!(matches!(
        read.arguments(),
        ToolCallArguments::Read(arguments) if arguments.path() == "Cargo.toml"
    ));
    assert!(matches!(
        write.arguments(),
        ToolCallArguments::Write(arguments)
            if arguments.path() == "src/lib.rs" && arguments.patch() == "patch"
    ));
}

#[test]
fn read_arguments_retain_invalid_repository_paths_for_feedback() {
    // Arrange
    let invalid_paths = [
        "",
        ".",
        "/",
        "/Cargo.toml",
        "C:\\Cargo.toml",
        "server\\share",
        "src//lib.rs",
        "src/./lib.rs",
        "../lib.rs",
        ".git",
        ".git/config",
        "nested/.GIT/index",
        "Cargo\0.toml",
    ];

    // Act
    let arguments = invalid_paths.map(|path| {
        serde_json::from_value::<ReadArguments>(json!({ "action": "file", "path": path }))
            .expect("invalid path should reach tool feedback")
    });

    // Assert
    for (arguments, path) in arguments.iter().zip(invalid_paths) {
        assert_eq!(arguments.path(), path);
        assert!(
            arguments
                .validation_error()
                .is_some_and(|error| error.contains("omit it to inspect the repository root"))
        );
    }
}

#[test]
fn read_arguments_reject_oversized_paths_before_feedback() {
    // Arrange
    let oversized_paths = ["a".repeat(MAX_PATH_BYTES + 1), "../".repeat(MAX_PATH_BYTES)];

    // Act
    let errors = oversized_paths.map(|path| {
        serde_json::from_value::<ReadArguments>(json!({ "action": "file", "path": path }))
            .expect_err("oversized path should fail decoding")
    });

    // Assert
    for error in errors {
        assert!(error.to_string().contains("path exceeds the byte limit"));
    }
}

#[test]
fn read_arguments_treat_optional_null_fields_as_omitted() {
    // Arrange
    let values = [
        json!({ "action": "file", "path": "Cargo.toml" }),
        json!({ "action": "file", "path": "Cargo.toml", "offset": null }),
        json!({ "action": "file", "path": "Cargo.toml", "limit": null }),
        json!({
            "action": "diff",
            "path": null,
            "query": null,
            "side": null,
            "offset": null,
            "limit": null
        }),
    ];

    // Act
    let arguments = values.map(|value| {
        serde_json::from_value::<ReadArguments>(value)
            .expect("optional null fields should decode as omissions")
    });

    // Assert
    assert!(
        arguments
            .iter()
            .all(|arguments| arguments.offset().is_none())
    );
    assert!(
        arguments
            .iter()
            .all(|arguments| arguments.limit().is_none())
    );
    assert_eq!(arguments[3].action(), ReadAction::Diff);
    assert_eq!(arguments[3].path_filter(), None);
}

#[test]
fn read_arguments_accept_maximum_ranges() {
    // Arrange
    let value = json!({
        "action": "file",
        "path": "Cargo.toml",
        "offset": u64::MAX,
        "limit": u64::MAX
    });

    // Act
    let arguments =
        serde_json::from_value::<ReadArguments>(value).expect("maximum u64 ranges should decode");

    // Assert
    assert_eq!(arguments.offset(), Some(u64::MAX));
    assert_eq!(arguments.limit(), Some(u64::MAX));
}

#[test]
fn read_arguments_accept_integral_decimal_and_exponent_ranges() {
    // Arrange
    let values = [
        (
            r#"{"action":"file","path":"Cargo.toml","offset":1.0,"limit":1e0}"#,
            (1, 1),
        ),
        (
            r#"{"action":"file","path":"Cargo.toml","offset":1e2,"limit":100e-2}"#,
            (100, 1),
        ),
        (
            r#"{"action":"file","path":"Cargo.toml","offset":18446744073709551615.0,"limit":18446744073709551615e0}"#,
            (u64::MAX, u64::MAX),
        ),
    ];

    // Act
    let arguments = values.map(|(value, expected)| {
        serde_json::from_str::<ReadArguments>(value)
            .map(|arguments| (arguments, expected))
            .expect("integral numeric forms should decode")
    });

    // Assert
    assert!(arguments.iter().all(|(arguments, expected)| {
        arguments.offset() == Some(expected.0) && arguments.limit() == Some(expected.1)
    }));
}

#[test]
fn read_arguments_reject_non_integral_or_out_of_range_numbers() {
    // Arrange
    let values = [
        r#"{"action":"file","path":"Cargo.toml","offset":-1}"#,
        r#"{"action":"file","path":"Cargo.toml","limit":1.5}"#,
        r#"{"action":"file","path":"Cargo.toml","limit":1e-1}"#,
        r#"{"action":"file","path":"Cargo.toml","offset":18446744073709551616}"#,
        r#"{"action":"file","path":"Cargo.toml","offset":100000000000000000000}"#,
        r#"{"action":"file","path":"Cargo.toml","offset":1e999999999999999999999}"#,
    ];

    // Act
    let errors = values.map(|value| {
        serde_json::from_str::<ReadArguments>(value)
            .expect_err("non-integral or out-of-range number should fail")
    });

    // Assert
    assert!(
        errors
            .into_iter()
            .all(|error| !error.to_string().is_empty())
    );
}

#[test]
fn read_arguments_accept_canonical_decimal_integer_strings() {
    // Arrange
    let values = [
        (
            r#"{"action":"file","path":"Cargo.toml","offset":"500","limit":"200"}"#,
            (500, 200),
        ),
        (
            r#"{"action":"show","path":"Cargo.toml","side":"head","offset":"1","limit":"18446744073709551615"}"#,
            (1, u64::MAX),
        ),
    ];

    // Act
    let arguments = values.map(|(value, expected)| {
        serde_json::from_str::<ReadArguments>(value)
            .map(|arguments| (arguments, expected))
            .expect("canonical integer strings should decode")
    });

    // Assert
    assert!(arguments.iter().all(|(arguments, expected)| {
        arguments.validation_error().is_none()
            && arguments.offset() == Some(expected.0)
            && arguments.limit() == Some(expected.1)
    }));
    assert_eq!(
        serde_json::to_value(&arguments[0].0).expect("arguments should serialize"),
        json!({ "path": "Cargo.toml", "offset": 500, "limit": 200 })
    );
}

#[test]
fn read_arguments_reject_non_canonical_or_out_of_range_integer_strings() {
    // Arrange
    let values = [
        ("\"\"", "decimal digits"),
        ("\"abc\"", "decimal digits"),
        ("\"-1\"", "decimal digits"),
        ("\"+1\"", "decimal digits"),
        ("\"1.0\"", "decimal digits"),
        ("\"1e2\"", "decimal digits"),
        ("\" 5\"", "decimal digits"),
        ("\"5 \"", "decimal digits"),
        ("\"05\"", "decimal digits"),
        ("\"0\"", "from 1 through u64::MAX"),
        ("\"18446744073709551616\"", "from 1 through u64::MAX"),
        ("true", "did not match"),
    ];

    // Act
    let errors = values.map(|(value, expected)| {
        let error = serde_json::from_str::<ReadArguments>(&format!(
            r#"{{"action":"file","path":"Cargo.toml","limit":{value}}}"#
        ))
        .expect_err("invalid integer string should fail");

        (error.to_string(), expected)
    });

    // Assert
    for (error, expected) in errors {
        assert!(
            error.contains(expected),
            "{error} should mention {expected}"
        );
    }
}

#[test]
fn tool_call_from_json_accepts_read_ranges_sent_as_strings() {
    // Arrange
    let arguments = r#"{"path":"src/lib.rs","offset":"500","limit":"200"}"#;

    // Act
    let call = ToolCall::from_json("call-1".to_string(), "read", arguments, None)
        .expect("string ranges should decode");

    // Assert
    let read = call.read_arguments().expect("call should be a read");
    assert_eq!(read.offset(), Some(500));
    assert_eq!(read.limit(), Some(200));
    assert_eq!(
        call.canonical_arguments()
            .expect("arguments should serialize"),
        r#"{"limit":200,"offset":500,"path":"src/lib.rs"}"#
    );
    assert_eq!(
        call.arguments_json().expect("arguments should replay"),
        arguments
    );
}

#[test]
fn read_capabilities_and_description_follow_the_selected_base() {
    // Arrange
    let base = ComparisonBase::fixture("repo");
    let comparison = json!({"action":"diff"});
    let show_base = json!({"action":"show", "side":"base", "path":"name.txt"});
    let show_head = json!({"action":"show", "side":"head", "path":"name.txt"});

    // Act
    let enabled = ToolDefinition::read_with_comparison_base(Some(&base));
    let disabled = ToolDefinition::read_with_comparison_base(None);
    let enabled_schema = Validator::new(enabled.parameters()).expect("enabled schema");
    let disabled_schema = Validator::new(disabled.parameters()).expect("disabled schema");

    // Assert
    assert!(enabled.description().contains(base.oid()));
    assert!(enabled_schema.is_valid(&comparison));
    assert!(enabled_schema.is_valid(&show_base));
    assert!(!disabled_schema.is_valid(&comparison));
    assert!(!disabled_schema.is_valid(&show_base));
    assert!(disabled_schema.is_valid(&show_head));
    // Without a base the schema alone withholds `diff` and `base`.
    assert_eq!(disabled.description(), READ_DESCRIPTION);
    assert!(
        serde_json::from_value::<ReadArguments>(json!({"action":"diff", "revision":"HEAD"}))
            .is_err()
    );
}

#[test]
fn malformed_arguments_keep_the_decoding_failure() {
    // Arrange
    let arguments = r#"{"path src/":"lib.rs"}"#;

    // Act
    let call = ToolCall::from_json("call-id".to_string(), "read", arguments, None)
        .expect("kept as malformed");

    // Assert
    let malformed = call.malformed_arguments().expect("malformed");
    assert_eq!(malformed.name(), "read");
    assert_eq!(malformed.raw(), arguments);
    assert!(malformed.reason().starts_with("unknown field `path src/`"));
    assert!(matches!(call.arguments(), ToolCallArguments::Malformed(found) if found == malformed));
}

#[test]
fn arguments_the_advertised_schema_allows_are_still_rejected_by_the_full_rules() {
    // Arrange
    let calls = [
        ("write", r#"{"path":"../lib.rs","patch":"+a"}"#),
        ("write", r#"{"path":"nested/.GIT/index","patch":"+a"}"#),
        ("write", r#"{"path":"src/lib.rs","patch":""}"#),
        ("read", r#"{"action":"file","path":"a.rs","offset":0}"#),
        (
            "read",
            r#"{"action":"file","path":"a.rs","limit":18446744073709551616}"#,
        ),
        ("read", r#"{"action":"search","query":"a\u0000b"}"#),
        ("bash", r#"{"command":""}"#),
    ];

    // Act
    let reasons = calls.map(|(name, arguments)| {
        let call = ToolCall::from_json("call-id".to_string(), name, arguments, None)
            .expect("kept as malformed");

        call.malformed_arguments()
            .map(|malformed| malformed.reason().to_string())
    });

    // Assert
    assert_eq!(
        reasons,
        [
            Some(
                "path must not contain empty, current-directory, or parent-directory components"
                    .to_string()
            ),
            Some("path must not access Git administrative state".to_string()),
            Some("patch must not be empty at line 1 column 32".to_string()),
            Some(
                "number must be an integer from 1 through u64::MAX at line 1 column 42".to_string()
            ),
            Some(
                "number must be an integer from 1 through u64::MAX at line 1 column 60".to_string()
            ),
            Some("query must not contain NUL at line 1 column 38".to_string()),
            Some("invalid Bash arguments".to_string()),
        ]
    );
}

#[test]
fn built_in_definitions_advertise_no_validation_keywords() {
    // Arrange
    let base = ComparisonBase::fixture("repo");
    let sandboxed = BashConfig::for_executor(
        Arc::new(IsolatingExecutor),
        "/bin/bash".into(),
        "revision".into(),
        Duration::from_secs(1),
        1024,
    )
    .expect("configuration")
    .with_unsandboxed_requests();
    let definitions = [
        ToolDefinition::read_with_comparison_base(None),
        ToolDefinition::read_with_comparison_base(Some(&base)),
        ToolDefinition::write(),
        ToolDefinition::bash(Enforcement::None),
        ToolDefinition::bash_for(&sandboxed),
    ];

    // Act
    let advertised = definitions
        .iter()
        .map(|definition| definition.parameters().to_string())
        .collect::<Vec<_>>();

    // Assert
    for (definition, advertised) in definitions.iter().zip(&advertised) {
        for keyword in super::VALIDATION_KEYWORDS {
            assert!(
                !advertised.contains(&format!("\"{keyword}\":")),
                "{} advertises `{keyword}`",
                definition.name()
            );
        }
        // The full schema, which repairs and validates arguments, keeps them.
        assert!(
            definition
                .validation_parameters()
                .to_string()
                .contains("\"minLength\":")
        );
        assert_eq!(
            definition.parameters(),
            &super::advertised_schema(definition.validation_parameters())
        );
    }
}

#[test]
fn advertised_schemas_keep_everything_but_validation_keywords() {
    // Arrange
    let schema = json!({
        "type": "object",
        "description": "Arguments.",
        "properties": {
            "pattern": {"type": "string", "pattern": "^a$", "description": "A glob."},
            "tags": {
                "type": "array",
                "items": {"type": "string", "enum": ["a", "b"], "maxLength": 1},
                "maxItems": 3
            },
            "anything": true
        },
        "required": ["pattern"],
        "additionalProperties": false,
        "not": {"required": ["tags"]}
    });

    // Act
    let advertised = super::advertised_schema(&schema);

    // Assert
    assert_eq!(
        advertised,
        json!({
            "type": "object",
            "description": "Arguments.",
            "properties": {
                "pattern": {"type": "string", "description": "A glob."},
                "tags": {
                    "type": "array",
                    "items": {"type": "string", "enum": ["a", "b"]},
                    "maxItems": 3
                },
                "anything": true
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    );
}

#[test]
fn host_definitions_are_advertised_and_validated_as_given() {
    // Arrange
    let parameters = json!({
        "type": "object",
        "properties": {"url": {"type": "string", "minLength": 1, "pattern": "^https://"}}
    });

    // Act
    let definition =
        ToolDefinition::new("fetch", "Fetch a URL.", parameters.clone()).expect("definition");

    // Assert
    assert_eq!(definition.parameters(), &parameters);
    assert_eq!(definition.validation_parameters(), &parameters);
}

#[test]
fn keeps_bounded_assistant_text_and_drops_blank_text() {
    // Arrange
    let call =
        || ToolCall::from_json("id".to_string(), "read", r#"{"path":"a.rs"}"#, None).expect("read");
    let oversized = "x".repeat(ag_router::RESPONSE_CONTENT_LIMIT_BYTES + 1);

    // Act
    let noted = call()
        .with_assistant_text(Some("a.rs defines alpha_one".to_string()))
        .expect("bounded text");
    let blank = call()
        .with_assistant_text(Some("\t ".to_string()))
        .expect("blank text");
    let error = call().with_assistant_text(Some(oversized));

    // Assert
    assert_eq!(noted.assistant_text(), Some("a.rs defines alpha_one"));
    assert!(!format!("{noted:?}").contains("alpha_one"));
    assert_eq!(blank.assistant_text(), None);
    assert_eq!(call().assistant_text(), None);
    assert!(matches!(
        error,
        Err(model::ModelError::ResponseContentTooLarge)
    ));
}

#[test]
fn tool_call_from_json_keeps_unknown_tools_verbatim() {
    // Arrange
    let raw = r#"{"file": "name.txt""#;

    // Act
    let call = ToolCall::from_json("call-id".to_string(), "read_file", raw, None)
        .expect("unknown tool call is kept");

    // Assert
    let unknown = call.unknown_tool().expect("unknown tool");
    assert_eq!((unknown.name(), unknown.raw()), ("read_file", raw));
    assert_eq!(call.name(), "read_file");
    assert_eq!(call.arguments_json().expect("raw"), raw);
    assert!(matches!(call.arguments(), ToolCallArguments::Unknown(_)));
    assert!(
        call.malformed_arguments().is_none()
            && call.read_arguments().is_none()
            && call.write_arguments().is_none()
    );
    assert!(
        ToolCall::from_json("call-id".to_string(), "read", r#"{"path":"a"}"#, None)
            .expect("read call")
            .unknown_tool()
            .is_none()
    );
}

#[test]
fn host_definitions_need_a_replayable_name_and_an_object_schema() {
    // Arrange
    let parameters = json!({"type": "object", "properties": {"url": {"type": "string"}}});

    // Act
    let definition = ToolDefinition::new("fetch-url_2", "Fetch a URL.", parameters.clone());
    let invalid_name = ToolDefinition::new("fetch.url", "Fetch a URL.", parameters.clone());
    let empty_name = ToolDefinition::new("", "Fetch a URL.", parameters);
    let invalid_parameters =
        ToolDefinition::new("fetch", "Fetch a URL.", json!({"type": "string"}));

    // Assert
    let definition = definition.expect("valid definition");
    assert_eq!(definition.name(), "fetch-url_2");
    assert_eq!(definition.description(), "Fetch a URL.");
    assert_eq!(
        definition.parameters()["properties"]["url"]["type"],
        "string"
    );
    let invalid_name = invalid_name.expect_err("invalid name");
    assert_eq!(
        invalid_name,
        ToolDefinitionError::InvalidName {
            name: "fetch.url".to_string()
        }
    );
    assert_eq!(
        invalid_name.to_string(),
        "tool name `fetch.url` must be 1 to 64 ASCII letters, digits, `_`, or `-`"
    );
    assert!(matches!(
        empty_name,
        Err(ToolDefinitionError::InvalidName { .. })
    ));
    let invalid_parameters = invalid_parameters.expect_err("invalid parameters");
    assert_eq!(invalid_parameters, ToolDefinitionError::InvalidParameters);
    assert_eq!(
        invalid_parameters.to_string(),
        r#"tool parameters must be a JSON Schema object with "type": "object""#
    );
}

#[test]
fn arguments_value_is_what_a_handler_receives() {
    // Arrange
    let call = |name: &str, raw: &str| {
        ToolCall::from_json("call-id".to_string(), name, raw, None).expect("tool call")
    };
    let read = call("read", r#"{"path":"a.txt","limit":"5"}"#);
    let write = call("write", r#"{"path":"a.txt","patch":"+x"}"#);
    let bash = call("bash", r#"{"command":"true"}"#);
    let host = call("fetch", r#"{"url":"https://example.com"}"#);
    let malformed = call("read", r#"{"path":"a.txt","extra":1}"#);
    let encoded = call("fetch", r#""{\"url\":\"https://example.com\"}""#);
    let unparsable = call("fetch", r#"{"url""#);
    let blank = call("fetch", " ");
    let not_object = call("fetch", "[1]");

    // Act / Assert
    assert_eq!(
        read.arguments_value().expect("read"),
        json!({"path": "a.txt", "limit": 5})
    );
    assert_eq!(
        write.arguments_value().expect("write"),
        json!({"path": "a.txt", "patch": "+x"})
    );
    assert_eq!(
        bash.arguments_value().expect("bash"),
        json!({"command": "true"})
    );
    assert_eq!(
        host.arguments_value().expect("host"),
        json!({"url": "https://example.com"})
    );
    assert_eq!(
        malformed.arguments_value().expect("malformed but JSON"),
        json!({"path": "a.txt", "extra": 1})
    );
    assert_eq!(
        encoded.arguments_value().expect("object in a JSON string"),
        json!({"url": "https://example.com"})
    );
    assert!(
        unparsable
            .arguments_value()
            .expect_err("not JSON")
            .starts_with("failed to parse function arguments: ")
    );
    assert_eq!(blank.arguments_value().expect("blank"), json!({}));
    assert_eq!(
        not_object.arguments_value().expect_err("not an object"),
        "function arguments must be a JSON object"
    );
}

#[test]
fn only_a_name_providers_cannot_replay_is_marked_renamed() {
    // Arrange
    let call = |name: &str| {
        ToolCall::from_json("call-id".to_string(), name, "{}", None).expect("tool call")
    };

    // Act
    let renamed = [
        call("lookup.issue"),
        call(&"x".repeat(65)),
        call("lookup_issue"),
    ]
    .map(|call| call.unknown_tool().expect("unknown tool").renamed());

    // Assert
    assert_eq!(renamed, [true, true, false]);
}

/// Bytes of the `name`, `description`, and `parameters` every provider wire
/// sends for `definition`, serialized as compact JSON.
fn serialized_size(definition: &ToolDefinition) -> usize {
    json!({
        "name": definition.name(),
        "description": definition.description(),
        "parameters": definition.parameters(),
    })
    .to_string()
    .len()
}

#[test]
fn built_in_definitions_stay_within_their_size_budgets() {
    // Arrange
    // Every request of every turn carries the definitions, so each budget
    // sits a little above the definition's current size. Raise one only for
    // guidance that fixes an observed model failure, and say so in the change.
    let base = ComparisonBase::fixture("repo");
    let sandboxed = BashConfig::for_executor(
        Arc::new(IsolatingExecutor),
        "/bin/bash".into(),
        "revision".into(),
        Duration::from_secs(1),
        1024,
    )
    .expect("configuration")
    .with_temporary_directory("/private/tmp/session".into())
    .expect("temporary directory")
    .with_unsandboxed_requests();
    let budgets = [
        (
            "read",
            ToolDefinition::read_with_comparison_base(None),
            1_400,
        ),
        (
            "read with a comparison base",
            ToolDefinition::read_with_comparison_base(Some(&base)),
            1_550,
        ),
        // Raised for `current`, the written lines that spare a confirming
        // re-read, which models were observed to make after a write.
        ("write", ToolDefinition::write(), 760),
        ("bash", ToolDefinition::bash(Enforcement::None), 400),
        (
            "bash in a filesystem sandbox",
            ToolDefinition::bash(Enforcement::FileSystem),
            750,
        ),
        (
            "bash in a full sandbox",
            ToolDefinition::bash(Enforcement::FileSystemAndNetwork),
            750,
        ),
        (
            "bash with a temporary directory and sandbox-exit requests",
            ToolDefinition::bash_for(&sandboxed),
            1_200,
        ),
        ("delegate", ToolDefinition::delegate(), 650),
    ];

    // Act
    let oversized = budgets
        .iter()
        .map(|(name, definition, budget)| (*name, serialized_size(definition), *budget))
        .filter(|(_, size, budget)| size > budget)
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(oversized, []);
}

#[test]
fn bash_points_scratch_files_at_a_granted_temporary_directory() {
    // Arrange
    let configuration = |executor: Arc<dyn BashExecutor>| {
        BashConfig::for_executor(
            executor,
            "/bin/bash".into(),
            "revision".into(),
            Duration::from_secs(1),
            1024,
        )
        .expect("configuration")
    };
    let with_directory = |executor| {
        configuration(executor)
            .with_temporary_directory("/private/tmp/session".into())
            .expect("temporary directory")
    };

    // Act
    let granted = ToolDefinition::bash_for(&with_directory(Arc::new(IsolatingExecutor)));
    let without = ToolDefinition::bash_for(&configuration(Arc::new(IsolatingExecutor)));
    let unenforced = ToolDefinition::bash_for(&with_directory(Arc::new(
        UnsandboxedExecutor::without_isolation(),
    )));

    // Assert
    assert_eq!(
        granted.description(),
        format!(
            "{} Write scratch files under `$TMPDIR`, not `/tmp`.",
            without.description()
        )
    );
    assert_eq!(
        without,
        ToolDefinition::bash(Enforcement::FileSystemAndNetwork)
    );
    assert_eq!(unenforced, ToolDefinition::bash(Enforcement::None));
}

#[test]
fn rejected_read_arguments_are_echoed_with_the_action_and_bounded_text() {
    // Arrange
    let long = "é".repeat(300);
    let decode = |value: Value| {
        serde_json::from_value::<ReadArguments>(value).expect("arguments should decode")
    };

    // Act
    let omitted_action = decode(json!({ "limit": "40" })).call_value();
    let search =
        decode(json!({ "action": "search", "query": long, "path": long, "ignore_case": true }))
            .call_value();

    // Assert
    assert_eq!(omitted_action, json!({ "action": "file", "limit": 40 }));
    let cut = format!("{}…", "é".repeat(256));
    assert_eq!(
        search,
        json!({ "action": "search", "ignore_case": true, "path": cut, "query": cut })
    );
}

#[test]
fn corrected_read_examples_keep_what_each_action_accepts() {
    // Arrange
    let cases = [
        (
            json!({ "action": "search", "limit": 40 }),
            json!({ "action": "search", "limit": 40, "query": "text to find" }),
        ),
        (
            json!({
                "action": "search", "query": "needle", "path": "../src", "offset": 2,
                "side": "head", "ignore_case": true
            }),
            json!({ "action": "search", "ignore_case": true, "query": "needle" }),
        ),
        (
            json!({ "query": "needle", "offset": 3 }),
            json!({ "action": "file", "offset": 3, "path": "src/lib.rs" }),
        ),
        (
            json!({ "action": "list", "path": "src", "offset": 2, "limit": 5 }),
            json!({ "action": "list", "limit": 5, "path": "src" }),
        ),
        (
            json!({ "action": "diff", "path": "src", "limit": 5, "ignore_case": true }),
            json!({ "action": "diff", "path": "src" }),
        ),
        (
            json!({ "action": "show", "path": "a.rs", "limit": 5 }),
            json!({ "action": "show", "limit": 5, "path": "a.rs", "side": "head" }),
        ),
        (
            json!({ "action": "show", "side": "base", "query": "needle" }),
            json!({ "action": "show", "path": "src/lib.rs", "side": "base" }),
        ),
    ];

    // Act
    let examples = cases.clone().map(|(rejected, _)| {
        let rejected =
            serde_json::from_value::<ReadArguments>(rejected).expect("arguments should decode");

        (rejected.validation_error(), rejected.corrected_example())
    });

    // Assert
    for ((error, example), (_, expected)) in examples.into_iter().zip(cases) {
        assert!(error.is_some());
        assert_eq!(example.call_value(), expected);
        assert_eq!(
            serde_json::from_value::<ReadArguments>(expected)
                .expect("an example should decode")
                .validation_error(),
            None
        );
    }
}

#[test]
fn replayed_arguments_keep_the_keys_and_order_the_model_sent() {
    // Arrange
    let sent = [
        (
            "read",
            r#"{"action":"search","query":"fn main","ignore_case":true,"limit":40}"#,
        ),
        ("read", r#"{"action":"file","path":"src/lib.rs","limit":5}"#),
        (
            "read",
            r#"{"limit":"5","path":"src/lib.rs","action":"read"}"#,
        ),
        ("write", r#"{"path":"a.txt","patch":"patch"}"#),
        ("write", r#"{"patch":"patch","path":"a.txt"}"#),
        (
            "bash",
            r#"{"outside_sandbox_reason":"why","command":"true"}"#,
        ),
    ];
    let spaced = r#"{ "path": "src/lib.rs",
        "offset": 10, "action": "file" }"#;
    let encoded = serde_json::to_string(r#"{"path":"a.rs","action":"file"}"#).expect("encode");

    // Act
    let replayed = sent.map(|(name, arguments)| {
        ToolCall::from_json("call-id".to_string(), name, arguments, None)
            .expect("tool call")
            .arguments_json()
            .expect("arguments")
    });
    let spaced = ToolCall::from_json("call-id".to_string(), "read", spaced, None).expect("call");
    let encoded = ToolCall::from_json("call-id".to_string(), "read", &encoded, None).expect("call");

    // Assert
    assert_eq!(replayed, sent.map(|(_, arguments)| arguments.to_string()));
    assert_eq!(
        spaced.arguments_json().expect("arguments"),
        r#"{"path":"src/lib.rs","offset":10,"action":"file"}"#
    );
    assert_eq!(
        spaced.canonical_arguments().expect("canonical arguments"),
        r#"{"offset":10,"path":"src/lib.rs"}"#
    );
    assert_eq!(
        encoded.arguments_json().expect("arguments"),
        r#"{"path":"a.rs","action":"file"}"#
    );
}

#[test]
fn repaired_arguments_run_while_the_call_replays_as_the_model_wrote_it() {
    // Arrange
    let sent = [
        (
            "read",
            r#"{"action":"search","query":"fn main","ignore_case":"True","path":null,"limit":"40"}"#,
            r#"{"ignore_case":true,"action":"search","limit":40,"query":"fn main"}"#,
        ),
        (
            "read",
            r#"{"action":"list","path":"","side":""}"#,
            r#"{"action":"list"}"#,
        ),
        (
            "write",
            r#"{"path":null,"patch":"--- a/a.txt\n+++ b/a.txt\n"}"#,
            r#"{"patch":"--- a/a.txt\n+++ b/a.txt\n","path":"a.txt"}"#,
        ),
        (
            "bash",
            r#"{"command":"true","timeout":"5","outside_sandbox_reason":""}"#,
            r#"{"command":"true"}"#,
        ),
    ];

    // Act
    let calls = sent.map(|(name, arguments, _)| {
        ToolCall::from_json("call-id".to_string(), name, arguments, None).expect("tool call")
    });

    // Assert
    for (call, (_, arguments, canonical)) in calls.iter().zip(sent) {
        assert!(call.malformed_arguments().is_none(), "{arguments}");
        assert_eq!(call.arguments_json().expect("arguments"), arguments);
        assert_eq!(
            serde_json::from_str::<Value>(&call.canonical_arguments().expect("canonical"))
                .expect("JSON"),
            serde_json::from_str::<Value>(canonical).expect("JSON")
        );
    }
    assert_eq!(
        calls[1].read_arguments().expect("read").validation_error(),
        None
    );
}

#[test]
fn a_built_in_call_reports_the_kinds_of_repair_its_decoding_made() {
    // Arrange
    let converted = [ArgumentRepair::ConvertedScalar];
    let sent: [(&str, &str, &[ArgumentRepair]); 6] = [
        ("read", r#"{"action":"list","path":"src"}"#, &[]),
        (
            "read",
            r#"{"action":"search","query":"fn main","ignore_case":"True","path":null}"#,
            &[
                ArgumentRepair::ConvertedScalar,
                ArgumentRepair::DroppedPlaceholder,
            ],
        ),
        (
            "read",
            r#"{"path":"a.rs","limit":"40","nope":1}"#,
            &converted,
        ),
        (
            "read",
            r#""{\"path\":\"a.rs\",\"limit\":\"40\"}""#,
            &converted,
        ),
        ("read", r#"{"path":"a.rs""#, &[]),
        ("fetch", r#"{"depth":"2","url":null}"#, &[]),
    ];

    // Act
    let calls = sent.map(|(name, arguments, _)| {
        ToolCall::from_json("call-id".to_string(), name, arguments, None).expect("tool call")
    });

    // Assert
    for (call, (_, arguments, repairs)) in calls.iter().zip(sent) {
        assert_eq!(call.argument_repairs(), repairs, "{arguments}");
    }
    assert!(
        calls[2].malformed_arguments().is_some(),
        "a repaired call its tool still cannot decode keeps its repairs"
    );
    assert!(calls[3].malformed_arguments().is_none());
    assert!(format!("{:?}", calls[1]).contains("repairs: [ConvertedScalar, DroppedPlaceholder]"));
}

#[test]
fn a_null_or_empty_required_read_field_is_rejected_as_missing() {
    // Arrange
    let sent = [
        (r#"{"action":"file","path":null}"#, vec!["path"]),
        (r#"{"action":"file","path":""}"#, vec!["path"]),
        (r#"{"action":"search","query":""}"#, vec!["query"]),
        (
            r#"{"action":"show","path":null,"side":null}"#,
            vec!["path", "side"],
        ),
    ];

    for (arguments, missing) in sent {
        // Act
        let call =
            ToolCall::from_json("call-id".to_string(), "read", arguments, None).expect("call");

        // Assert
        let read = call.read_arguments().expect("kept for corrective feedback");
        assert!(read.validation_error().is_some(), "{arguments}");
        assert_eq!(read.missing_fields(), missing, "{arguments}");
        assert_eq!(call.arguments_json().expect("arguments"), arguments);
    }
}

#[test]
fn calls_sent_in_any_key_order_compare_as_one_canonical_call() {
    // Arrange
    let orders = [
        r#"{"action":"file","path":"src/lib.rs","limit":5}"#,
        r#"{"limit":5,"path":"src/lib.rs"}"#,
        r#"{"path":"src/lib.rs","limit":"5","action":"read"}"#,
    ];

    // Act
    let canonical = orders.map(|arguments| {
        ToolCall::from_json("call-id".to_string(), "read", arguments, None)
            .expect("tool call")
            .canonical_arguments()
            .expect("canonical arguments")
    });

    // Assert
    assert_eq!(
        canonical,
        [r#"{"limit":5,"path":"src/lib.rs"}"#; 3].map(str::to_string)
    );
}

/// Returns one schema-valid value for the built-in tool property `name`;
/// `None` for a property that needs a sample added here.
fn sample_argument(name: &str) -> Option<Value> {
    Some(match name {
        "action" => json!("search"),
        "command" => json!("true"),
        "ignore_case" => json!(true),
        "limit" => json!(2),
        "offset" => json!(1),
        "outside_sandbox_reason" => json!("why"),
        "patch" => json!("patch"),
        "path" => json!("src/lib.rs"),
        "query" => json!("needle"),
        "side" => json!("head"),
        _ => return None,
    })
}

#[test]
fn every_built_in_replays_its_arguments_in_the_declared_property_order() {
    // Arrange
    let requests = BashConfig::for_executor(
        Arc::new(IsolatingExecutor),
        "/bin/bash".into(),
        "revision".into(),
        Duration::from_secs(1),
        1024,
    )
    .expect("configuration")
    .with_unsandboxed_requests();
    let definitions = [
        ToolDefinition::read(),
        ToolDefinition::read_with_comparison_base(None),
        ToolDefinition::write(),
        ToolDefinition::bash(Enforcement::None),
        ToolDefinition::bash_for(&requests),
    ];

    for definition in definitions {
        let declared: Vec<String> = definition.parameters()["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .cloned()
            .collect();
        let sent = Value::Object(
            declared
                .iter()
                .map(|name| {
                    let sample = sample_argument(name)
                        .expect("every built-in tool property should have a sample");

                    (name.clone(), sample)
                })
                .collect(),
        )
        .to_string();

        // Act
        let call = ToolCall::from_json("call-id".to_string(), definition.name(), &sent, None)
            .expect("tool call");
        let replayed = call.arguments_json().expect("arguments");

        // Assert
        // A model writes its arguments in the declared order, and one that
        // sees them replayed in another order starts to imitate that order.
        assert!(call.malformed_arguments().is_none(), "{call:?}");
        assert_eq!(replayed, sent, "{}", definition.name());
        let replayed_keys: Vec<String> = serde_json::from_str::<Value>(&replayed)
            .expect("replayed JSON")
            .as_object()
            .expect("replayed object")
            .keys()
            .cloned()
            .collect();
        assert_eq!(replayed_keys, declared, "{}", definition.name());
        // A rejected `read` echoes the call and an example in that order too.
        if let Some(read) = call.read_arguments() {
            let echoed_keys: Vec<String> = read
                .call_value()
                .as_object()
                .expect("echoed object")
                .keys()
                .cloned()
                .collect();
            assert_eq!(echoed_keys, declared);
            // Every field the arguments serialize is echoed, so a new
            // field cannot be left out of the echo unnoticed.
            let mut serialized_keys: Vec<String> = json!(read)
                .as_object()
                .expect("serialized object")
                .keys()
                .cloned()
                .collect();
            let mut sorted_echo = echoed_keys;
            serialized_keys.sort();
            sorted_echo.sort();
            assert_eq!(sorted_echo, serialized_keys);
        }
    }
}

#[test]
fn a_resolved_read_path_takes_the_place_of_the_path_the_model_sent() {
    // Arrange
    let call = |arguments: &str| {
        ToolCall::from_json("call-id".to_string(), "read", arguments, None).expect("tool call")
    };
    let mut file = call(r#"{"action":"file","path":"/repo/src/lib.rs","limit":5}"#);
    let mut list = call(r#"{"action":"list","path":"/","limit":5}"#);
    let resolved_file = file
        .read_arguments()
        .expect("read arguments")
        .with_path(Some("src/lib.rs".to_string()));
    let resolved_list = list
        .read_arguments()
        .expect("read arguments")
        .with_path(None);

    // Act
    file.resolve_read(resolved_file);
    list.resolve_read(resolved_list);

    // Assert
    assert_eq!(
        file.arguments_json().expect("arguments"),
        r#"{"action":"file","path":"src/lib.rs","limit":5}"#
    );
    assert_eq!(
        file.read_arguments().expect("read arguments").path(),
        "src/lib.rs"
    );
    assert_eq!(
        list.arguments_json().expect("arguments"),
        r#"{"action":"list","limit":5}"#
    );
    assert_eq!(
        list.read_arguments().expect("read arguments").path_filter(),
        None
    );
}

#[test]
fn arguments_sent_as_an_array_replay_as_the_canonical_object() {
    // Arrange
    // Derived decoding also accepts the fields as an array, in order.
    let sent = [
        ("bash", r#"["ls"]"#, r#"{"command":"ls"}"#),
        (
            "write",
            r#"["long patch","a.txt"]"#,
            r#"{"patch":"long patch","path":"a.txt"}"#,
        ),
    ];

    for (name, arguments, canonical) in sent {
        // Act
        let call =
            ToolCall::from_json("call-id".to_string(), name, arguments, None).expect("tool call");

        // Assert
        assert!(call.malformed_arguments().is_none(), "{call:?}");
        assert_eq!(call.arguments_json().expect("arguments"), canonical);
        assert!(call.arguments_with(&[("path", Some("b.txt"))]).is_some());
    }
}

#[test]
fn ignored_arguments_replay_only_as_short_scalars() {
    // Arrange
    let long = "x".repeat(MAX_IGNORED_ARGUMENT_BYTES);
    let digits = "9".repeat(MAX_IGNORED_ARGUMENT_BYTES + 1);
    let fits = format!(
        r#"{{"timeout":"{}","command":"true"}}"#,
        &long[..MAX_IGNORED_ARGUMENT_BYTES - 2]
    );
    let cases = [
        (
            r#"{"timeout":120000,"command":"true","timeout_ms":null}"#.to_string(),
            r#"{"timeout":120000,"command":"true","timeout_ms":null}"#.to_string(),
        ),
        (fits.clone(), fits),
        (
            format!(r#"{{"timeout":"{long}","command":"true"}}"#),
            r#"{"command":"true"}"#.to_string(),
        ),
        (
            format!(r#"{{"command":"true","timeout":{digits}}}"#),
            r#"{"command":"true"}"#.to_string(),
        ),
        (
            r#"{"timeout":[1,2],"command":"true","timeout_ms":{"a":1}}"#.to_string(),
            r#"{"command":"true"}"#.to_string(),
        ),
    ];

    for (sent, replayed) in cases {
        // Act
        let call =
            ToolCall::from_json("call-id".to_string(), "bash", &sent, None).expect("tool call");

        // Assert
        assert_eq!(call.arguments_json().expect("arguments"), replayed);
    }
}

#[test]
fn arguments_with_sets_and_removes_keys_in_place() {
    // Arrange
    let write = ToolCall::from_json(
        "call-id".to_string(),
        "write",
        r#"{"path":"a.txt","patch":"long patch"}"#,
        None,
    )
    .expect("write call");
    let unknown =
        ToolCall::from_json("call-id".to_string(), "lookup", "not json", None).expect("call");
    let listed = ToolCall::from_json("call-id".to_string(), "lookup", "[1]", None).expect("call");

    // Act
    let replaced = write.arguments_with(&[("patch", Some("note")), ("added", Some("x"))]);
    let removed = write.arguments_with(&[("path", None)]);

    // Assert
    assert_eq!(
        replaced.as_deref(),
        Some(r#"{"path":"a.txt","patch":"note","added":"x"}"#)
    );
    assert_eq!(removed.as_deref(), Some(r#"{"patch":"long patch"}"#));
    assert_eq!(unknown.arguments_with(&[("path", None)]), None);
    assert_eq!(listed.arguments_with(&[("path", None)]), None);
}
