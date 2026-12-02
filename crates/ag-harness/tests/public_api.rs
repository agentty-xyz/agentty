//! External-consumer coverage for the `ag-harness` model traits.

#[cfg(test)]
#[path = "support/public_store.rs"]
mod public_store;

#[cfg(test)]
#[path = "support/catalog_registration.rs"]
mod catalog_registration_test;

#[cfg(test)]
#[path = "support/compaction.rs"]
mod compaction_test;

#[cfg(test)]
#[path = "support/model_registry.rs"]
mod model_registry_test;

#[cfg(test)]
#[path = "support/recovery.rs"]
mod recovery_test;

#[cfg(test)]
#[path = "support/continuation.rs"]
mod continuation_test;

#[cfg(test)]
#[path = "support/run_cost.rs"]
mod run_cost_test;

#[cfg(test)]
#[path = "support/transcript.rs"]
mod transcript_test;

#[cfg(test)]
#[path = "support/repository.rs"]
mod repository_fixture;

#[cfg(test)]
#[path = "support/context_budget.rs"]
mod context_budget_fixture;

#[cfg(test)]
#[path = "support/model_profile.rs"]
mod model_profile_fixture;

#[cfg(test)]
#[cfg(feature = "sqlite")]
#[path = "support/shared_harness.rs"]
mod shared_harness_test;

#[cfg(test)]
#[path = "support/run.rs"]
mod run_test;

#[cfg(test)]
#[path = "support/run_events.rs"]
mod run_events_test;

#[cfg(test)]
#[cfg(feature = "native-sandbox")]
#[path = "support/run_sandbox.rs"]
mod run_sandbox_test;

#[cfg(test)]
#[cfg(feature = "providers-compat")]
#[path = "support/run_deltas.rs"]
mod run_deltas_test;

#[cfg(test)]
#[cfg(feature = "providers-compat")]
#[path = "support/run_retries.rs"]
mod run_retries_test;

#[cfg(test)]
#[path = "support/run_options.rs"]
mod run_options_test;

#[cfg(test)]
#[path = "support/run_limits.rs"]
mod run_limits_test;

#[cfg(test)]
#[cfg(feature = "sqlite")]
#[path = "support/legacy_store.rs"]
mod legacy_store_test;

#[cfg(test)]
#[path = "support/run_budget.rs"]
mod run_budget_test;

use std::error::Error;
use std::ffi::OsString;
use std::io::{self, Cursor};
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
#[cfg(feature = "sqlite")]
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use ag_harness::bash::{
    BashConfig, BashError, BashExecutor, BashProcess, CommandCleanupScope, CommandOutcome,
    CommandTermination, Enforcement, ExecutionAccess, ExecutionCommand, ExecutionError,
    ExecutionPolicy, MainExit, OutputStream, ProcessEvent, UnsandboxedExecutor,
};
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use ag_harness::catalog::CatalogError;
use ag_harness::catalog::{Capabilities, CostTier, ModelId, ModelSpec, Pricing, PricingSource};
use ag_harness::lifecycle::LifecycleEventKind;
#[cfg(feature = "sqlite")]
use ag_harness::lifecycle::{ContextSummaryErrorType, ContextSummaryTrigger};
#[cfg(feature = "otel")]
use ag_harness::lifecycle::{LifecycleMetrics, LifecycleObserverSet, LifecycleTraceObserver};
#[cfg(feature = "sqlite")]
use ag_harness::model::ContextSummaryPolicy;
#[cfg(any(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
use ag_harness::model::ModelClient;
#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
use ag_harness::model::ReasoningFamily;
use ag_harness::model::{
    CompletionMetadata, CompletionUsage, ContextBudget, ModelCapabilities, ModelCompletion,
    ModelMessage, ModelMetadata, ModelProfile, ModelRegistry, ModelRequest, ModelResponse,
};
#[cfg(feature = "providers-compat")]
use ag_harness::provider::OpenAiCompatibleConfig;
#[cfg(feature = "providers-openai")]
use ag_harness::provider::OpenAiConfig;
#[cfg(feature = "providers-anthropic")]
use ag_harness::provider::{AnthropicConfig, CLAUDE_OPUS_5_5, DEFAULT_ANTHROPIC_BASE_URL};
#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
use ag_harness::provider::{
    Auth, EffortNames, ProviderSpec, ProviderSpecError, ReasoningMapping, ThinkingOptions,
    WireProtocol,
};
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use ag_harness::provider::{
    ChatGptCredentials, ModelConfiguration, ModelProvider, QWEN_PLUS, QWEN3_8_FLASH,
};
use ag_harness::recovery::ExecutionIdentity;
use ag_harness::store::MemoryStore;
#[cfg(feature = "sqlite")]
use ag_harness::store::{SessionInfo, WriteStatus};
#[cfg(feature = "sqlite")]
use ag_harness::tool::LocalFileSystem;
use ag_harness::tool::{FileSystem, ToolCall, ToolDefinition};
#[cfg(feature = "sqlite")]
use ag_harness::{ComparisonBase, Session, SessionBuilder};
use ag_harness::{
    ErrorKind, Harness, HarnessBuildError, HarnessError, ImageContent, ImageMediaType, InputBlock,
    Model, ModelCatalog, ModelError, ModelSelector, OutputSchema, OutputSchemaError, Repository,
    RepositoryError, Role, RunError, RunOutput, RunRequest, SessionError, ToolSet, TurnError,
    TurnInput, TurnInputError, TurnOptions, TurnRange,
};
use async_trait::async_trait;
use serde_json::json;
use tokio::io::AsyncRead;

use crate::context_budget_fixture::unbounded_context_budget;
use crate::model_profile_fixture::unbounded_model_profile;

struct ExternalToolModel {
    batched: bool,
    requests: Arc<Mutex<Vec<Vec<ModelMessage>>>>,
}

#[async_trait]
impl Model for ExternalToolModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        self.requests
            .lock()
            .map_err(|_| ModelError::request(io::Error::other("request recorder poisoned")))?
            .push(request.messages().to_vec());

        let response = match request.messages().last() {
            Some(ModelMessage::User(prompt)) if prompt == "Read the name" => {
                let call = ToolCall::from_json(
                    "read-name".to_string(),
                    "read",
                    r#"{"path":"name.txt"}"#,
                    Some("provider replay context".to_string()),
                )?;
                if self.batched {
                    let second = ToolCall::from_json(
                        "read-again".to_string(),
                        "read",
                        r#"{"path":"name.txt"}"#,
                        None,
                    )?;

                    return Ok(ModelCompletion::from_response(ModelResponse::ToolCalls(
                        vec![call, second],
                    )));
                }

                Ok(ModelResponse::ToolCall(call))
            }
            Some(ModelMessage::ToolResult { content, .. }) => {
                let result: serde_json::Value =
                    serde_json::from_str(content).map_err(ModelError::request)?;
                // A denied call is answered with an error result instead.
                let name = result["content"]
                    .as_str()
                    .or_else(|| result["error"].as_str())
                    .ok_or(ModelError::InvalidResponse)?;

                Ok(ModelResponse::Output(json!({ "name": name.trim() })))
            }
            Some(ModelMessage::User(_)) => {
                let previous = request
                    .messages()
                    .iter()
                    .rev()
                    .find_map(|message| {
                        if let ModelMessage::Assistant(output) = message {
                            return Some(output);
                        }

                        None
                    })
                    .ok_or(ModelError::InvalidResponse)?;

                Ok(ModelResponse::Output(
                    serde_json::from_str(previous).map_err(ModelError::request)?,
                ))
            }
            _ => Err(ModelError::InvalidResponse),
        }?;

        Ok(ModelCompletion::from_response(response))
    }
}

struct NameFileSystem;

#[async_trait]
impl FileSystem for NameFileSystem {
    async fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        Ok(path.to_path_buf())
    }

    async fn open_beneath(
        &self,
        root: &Path,
        path: &Path,
    ) -> io::Result<Box<dyn AsyncRead + Send + Unpin>> {
        assert!(root.is_absolute());
        assert_eq!(path, Path::new("name.txt"));

        Ok(Box::new(Cursor::new(b"Ada\n")))
    }

    async fn replace_beneath(
        &self,
        _root: &Path,
        _path: &Path,
        _expected: Option<Vec<u8>>,
        _content: Vec<u8>,
    ) -> io::Result<()> {
        Err(io::Error::other("read-only fixture"))
    }
}

#[test]
fn external_repository_configuration_rejects_relative_git_executable() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let repository = tempfile::tempdir()?;

    // Act
    let error = Repository::new(repository.path(), "git")
        .expect_err("relative Git executable should be rejected");

    // Assert
    assert!(matches!(
        error,
        RepositoryError::GitExecutableNotAbsolute { .. }
    ));

    Ok(())
}

#[tokio::test]
async fn external_model_reads_tool_results_and_retains_chat_history() -> Result<(), Box<dyn Error>>
{
    for batched in [false, true] {
        for store in public_store::stores().await {
            // Arrange
            let requests = Arc::new(Mutex::new(Vec::new()));
            let model = ExternalToolModel {
                batched,
                requests: Arc::clone(&requests),
            };
            let directory = tempfile::tempdir()?;
            let repository = repository_fixture::repository_with_host_git(directory.path());
            let harness = Harness::new(model, unbounded_context_budget())
                .store(store)
                .repository(repository)
                .file_system(NameFileSystem)
                .tools(ToolSet::empty().with_read());
            let mut chat = harness
                .session(format!("external-{batched}"), extraction_schema()?)
                .system_prompt("Extract names")
                .create()
                .await?;

            // Act
            drop(harness);
            let (first, second) = tokio::spawn(async move {
                let first = chat.send("Read the name").await?;
                let second = chat.send("Recall the name").await?;

                Ok::<_, SessionError>((first, second))
            })
            .await??;

            // Assert
            assert_eq!(first.output(), &json!({ "name": "Ada" }));
            assert_eq!(second.output(), first.output());
            assert_eq!(
                first.report().tool_calls().len(),
                if batched { 2 } else { 1 }
            );
            assert_eq!(second.report().tool_calls().len(), 0);
            let requests = requests
                .lock()
                .expect("request recorder should not be poisoned");
            assert_eq!(requests.len(), 3);
            assert!(
                matches!(requests[0].as_slice(), [ModelMessage::System(system), ModelMessage::User(prompt)]
            if system == "Extract names" && prompt == "Read the name")
            );
            let calls = match &requests[1][2] {
                ModelMessage::AssistantToolCall(call) if !batched => std::slice::from_ref(call),
                ModelMessage::AssistantToolCalls(calls) if batched => calls.as_slice(),
                message => return Err(format!("unexpected assistant message: {message:?}").into()),
            };
            assert_eq!(requests[1].len(), 3 + calls.len());
            assert_eq!(
                calls[0].reasoning_content(),
                Some("provider replay context")
            );
            assert_eq!(calls[0].arguments_json()?, r#"{"path":"name.txt"}"#);
            for (call, result) in calls.iter().zip(&requests[1][3..]) {
                assert!(
                    matches!(result, ModelMessage::ToolResult { call_id, content, name }
                if call_id == call.id() && name == "read" && content.contains("Ada"))
                );
            }
            assert_eq!(&requests[2][..requests[1].len()], requests[1].as_slice());
            assert!(matches!(&requests[2][requests[1].len()..],
            [ModelMessage::Assistant(output), ModelMessage::User(prompt)]
                if serde_json::from_str::<serde_json::Value>(output)? == *first.output()
                    && prompt == "Recall the name"));
        }
    }
    Ok(())
}

#[test]
fn external_adapter_enforces_tool_call_identifier_limits() -> Result<(), Box<dyn Error>> {
    for (name, arguments) in [
        ("read", r#"{"path":"name.txt"}"#),
        ("write", r#"{"path":"name.txt","patch":"patch"}"#),
    ] {
        // Arrange
        let invalid_identifiers = [
            String::new(),
            " \t\n".to_string(),
            "x".repeat(1025),
            "é".repeat(513),
        ];
        let boundary_id = "é".repeat(512);

        // Act
        let rejected = invalid_identifiers.map(|id| ToolCall::from_json(id, name, arguments, None));
        let accepted = ToolCall::from_json(boundary_id.clone(), name, arguments, None)?;

        // Assert
        assert!(
            rejected
                .iter()
                .all(|result| matches!(result, Err(ModelError::InvalidToolCallId)))
        );
        assert_eq!(accepted.id(), boundary_id);
    }

    Ok(())
}

#[test]
fn external_adapter_constructs_a_validated_write_call() -> Result<(), Box<dyn Error>> {
    // Arrange
    let arguments = json!({
        "path": "name.txt",
        "patch": "--- a/name.txt\n+++ b/name.txt\n@@ -1 +1 @@\n-Ada\n+Grace\n"
    });

    // Act
    let call = ToolCall::from_json(
        "write-name".to_string(),
        "write",
        &arguments.to_string(),
        None,
    )?;
    let invalid = ToolCall::from_json(
        "unsafe".to_string(),
        "write",
        r#"{"path":"../secret","patch":"patch"}"#,
        None,
    );

    // Assert
    assert_eq!(
        call.write_arguments().expect("write arguments").path(),
        "name.txt"
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&call.arguments_json()?)?,
        arguments
    );
    let invalid = invalid?;
    let malformed = invalid
        .malformed_arguments()
        .ok_or("unsafe path kept as malformed")?;
    assert_eq!(invalid.name(), "write");
    assert_eq!(malformed.raw(), r#"{"path":"../secret","patch":"patch"}"#);
    assert!(malformed.reason().contains("path"));
    assert!(matches!(
        invalid.arguments(),
        ag_harness::tool::ToolCallArguments::Malformed(_)
    ));
    assert!(invalid.write_arguments().is_none());

    Ok(())
}

#[tokio::test]
async fn external_tool_call_still_requires_harness_permission() -> Result<(), Box<dyn Error>> {
    // Arrange
    let harness = Harness::new(
        ExternalToolModel {
            batched: false,
            requests: Arc::new(Mutex::new(Vec::new())),
        },
        unbounded_context_budget(),
    );

    // Act
    let outcome = harness
        .run_once("Read the name", extraction_schema()?)
        .await?;

    // Assert
    assert_eq!(
        outcome.output(),
        &json!({"name": "tool `read` is not available in this turn"})
    );

    Ok(())
}

struct ExternalModel;

#[async_trait]
impl Model for ExternalModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        Ok(ModelCompletion::from_response(ModelResponse::Output(
            json!({
                "name": "Ada"
            }),
        )))
    }
}

struct ExternalMetadataModel;

/// Compiles only while `Harness` stays a cloneable handle that can move
/// into and be shared across spawned tasks.
const _: fn() = || {
    fn assert_shareable<T: Clone + Send + Sync + 'static>() {}
    assert_shareable::<Harness>();
    assert_shareable::<ag_harness::ToolSet>();
    assert_shareable::<ag_harness::tool::ToolContext>();
};

/// A host tool an external crate defines.
struct Clock(ag_harness::tool::ToolDefinition);

#[async_trait]
impl ag_harness::ToolHandler for Clock {
    fn definition(&self) -> ag_harness::tool::ToolDefinition {
        self.0.clone()
    }

    fn effects(&self) -> ag_harness::tool::ToolEffects {
        ag_harness::tool::ToolEffects::ReadOnly
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
        context: ag_harness::tool::ToolContext,
    ) -> Result<ag_harness::tool::ToolOutput, ag_harness::tool::ToolError> {
        Ok(ag_harness::tool::ToolOutput::new(
            json!({"call": context.call_id()}).to_string(),
        ))
    }
}

/// Calls `clock` once, then answers with the call's result.
struct ClockModel;

#[async_trait]
impl Model for ClockModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let response = match request.messages().last() {
            Some(ModelMessage::ToolResult { content, .. }) => ModelResponse::Output(json!({
                "clock": serde_json::from_str::<serde_json::Value>(content)
                    .map_err(ModelError::request)?,
            })),
            _ => ModelResponse::ToolCall(ToolCall::from_json(
                "call_1".to_string(),
                "clock",
                "{}",
                None,
            )?),
        };

        Ok(ModelCompletion::from_response(response))
    }
}

#[tokio::test]
async fn external_consumer_runs_a_turn_with_its_tool_handler() -> Result<(), Box<dyn Error>> {
    // Arrange
    let definition = ToolDefinition::new("clock", "Read the clock.", json!({"type": "object"}))?;
    let tools = ag_harness::ToolSet::builder()
        .handler(Arc::new(Clock(definition)))
        .build()?;
    let harness = Harness::builder()
        .model(Arc::new(ClockModel))
        .context_budget(unbounded_context_budget())
        .tools(tools)
        .build()?;

    // Act
    let outcome = harness
        .run(
            RunRequest::new("What time is it?")
                .output(OutputSchema::new(json!({"type": "object"}))?),
        )
        .await;

    // Assert
    assert!(matches!(
        outcome.result?,
        RunOutput::Json(output) if output == json!({"clock": {"call": "call_1"}})
    ));
    assert!(matches!(
        outcome.report.tool_calls(),
        [ag_harness::turn::ToolActivity::Host {
            outcome: ag_harness::turn::HostToolOutcome::Completed,
            tool,
            ..
        }] if tool == "clock"
    ));

    Ok(())
}

/// A host tool that changes state, which an approval handler gates.
struct Launch(ToolDefinition);

#[async_trait]
impl ag_harness::ToolHandler for Launch {
    fn definition(&self) -> ToolDefinition {
        self.0.clone()
    }

    fn effects(&self) -> ag_harness::tool::ToolEffects {
        ag_harness::tool::ToolEffects::Executes
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
        _context: ag_harness::tool::ToolContext,
    ) -> Result<ag_harness::tool::ToolOutput, ag_harness::tool::ToolError> {
        Err(ag_harness::tool::ToolError::failed(
            "a denied call never runs",
        ))
    }
}

/// An approval handler an external crate defines, denying every call.
struct DenyLaunches;

#[async_trait]
impl ag_harness::ApprovalHandler for DenyLaunches {
    async fn decide(&self, request: &ag_harness::ApprovalRequest) -> ag_harness::Decision {
        ag_harness::Decision::Deny {
            feedback: format!("{} needs a human", request.tool),
        }
    }
}

/// Calls `launch` once, then answers with the call's result.
struct LaunchModel;

#[async_trait]
impl Model for LaunchModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let response = match request.messages().last() {
            Some(ModelMessage::ToolResult { content, .. }) => ModelResponse::Output(json!({
                "launch": serde_json::from_str::<serde_json::Value>(content)
                    .map_err(ModelError::request)?,
            })),
            _ => ModelResponse::ToolCall(ToolCall::from_json(
                "call_1".to_string(),
                "launch",
                "{}",
                None,
            )?),
        };

        Ok(ModelCompletion::from_response(response))
    }
}

#[tokio::test]
async fn external_consumer_denies_a_call_with_its_approval_handler() -> Result<(), Box<dyn Error>> {
    // Arrange
    let definition = ToolDefinition::new("launch", "Launch it.", json!({"type": "object"}))?;
    let tools = ag_harness::ToolSet::builder()
        .handler(Arc::new(Launch(definition)))
        .build()?;
    let harness = Harness::builder()
        .model(Arc::new(LaunchModel))
        .context_budget(unbounded_context_budget())
        .tools(tools)
        .approval(Arc::new(DenyLaunches))
        .approval_timeout(std::time::Duration::from_secs(60))
        .build()?;

    // Act
    let outcome = harness
        .run(RunRequest::new("Launch.").output(OutputSchema::new(json!({"type": "object"}))?))
        .await;

    // Assert
    assert!(matches!(
        outcome.result?,
        RunOutput::Json(output)
            if output == json!({"launch": {"error": "launch needs a human", "status": "denied"}})
    ));

    Ok(())
}

/// Calls `read` and `write` together, records the tools each request
/// advertises, and answers with every tool result by call ID.
struct ReadAndWriteModel {
    advertised: Arc<Mutex<Vec<Vec<String>>>>,
}

#[async_trait]
impl Model for ReadAndWriteModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        self.advertised
            .lock()
            .map_err(|_| ModelError::request(io::Error::other("advertised lock poisoned")))?
            .push(
                request
                    .tools()
                    .iter()
                    .map(|tool| tool.name().to_string())
                    .collect(),
            );
        let results = request
            .messages()
            .iter()
            .filter_map(|message| match message {
                ModelMessage::ToolResult {
                    call_id, content, ..
                } => Some((call_id.clone(), json!(content))),
                _ => None,
            })
            .collect::<serde_json::Map<_, _>>();
        let response = if results.is_empty() {
            ModelResponse::ToolCalls(vec![
                ToolCall::from_json("read".into(), "read", r#"{"path":"name.txt"}"#, None)?,
                ToolCall::from_json(
                    "write".into(),
                    "write",
                    r#"{"path":"name.txt","patch":"+Grace"}"#,
                    None,
                )?,
            ])
        } else {
            ModelResponse::Output(serde_json::Value::Object(results))
        };

        Ok(ModelCompletion::from_response(response))
    }
}

#[tokio::test]
async fn external_consumer_restricts_built_ins_with_a_tool_set_alone() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let read_only = ToolSet::empty().with_read();
    let advertised = Arc::new(Mutex::new(Vec::new()));
    let directory = tempfile::tempdir()?;
    let unrepositoried = Harness::builder()
        .model(Arc::new(ExternalModel))
        .context_budget(unbounded_context_budget())
        .tools(read_only.clone())
        .build()
        .err()
        .ok_or("a built-in needs a repository")?;
    let harness = Harness::builder()
        .model(Arc::new(ReadAndWriteModel {
            advertised: Arc::clone(&advertised),
        }))
        .context_budget(unbounded_context_budget())
        .repository(repository_fixture::repository_with_host_git(
            directory.path(),
        ))
        .file_system(NameFileSystem)
        .tools(read_only)
        .build()?;

    // Act
    let outcome = harness
        .run(
            RunRequest::new("Read and write the name")
                .output(OutputSchema::new(json!({"type": "object"}))?),
        )
        .await;

    // Assert
    assert!(matches!(
        unrepositoried.get_ref().downcast_ref::<HarnessBuildError>(),
        Some(HarnessBuildError::RepositoryRequired)
    ));
    let RunOutput::Json(results) = outcome.result? else {
        return Err("JSON output expected".into());
    };
    assert!(
        results["read"]
            .as_str()
            .is_some_and(|read| read.contains("Ada")),
        "{results}"
    );
    let write: serde_json::Value =
        serde_json::from_str(results["write"].as_str().ok_or("write result")?)?;
    assert_eq!(write["status"], "unavailable");
    assert_eq!(
        advertised
            .lock()
            .map_err(|_| io::Error::other("advertised lock poisoned"))?[0],
        ["read"]
    );
    assert!(matches!(
        outcome.report.tool_calls(),
        [
            ag_harness::turn::ToolActivity::Read { .. },
            ag_harness::turn::ToolActivity::Unavailable { tool, .. },
        ] if tool == "write"
    ));

    Ok(())
}

#[test]
fn external_consumer_turn_options_offer_their_latest_tool_set() {
    // Arrange
    let schema = OutputSchema::new(json!({"type": "object"})).expect("schema");
    let read_only = ToolSet::empty().with_read();
    let definition =
        ToolDefinition::new("clock", "Read the clock.", json!({"type": "object"})).expect("tool");
    let host_only = ToolSet::builder()
        .handler(Arc::new(Clock(definition)))
        .build()
        .expect("tool set");

    // Act
    let options = TurnOptions::from_output(schema.clone()).with_tools(read_only.clone());
    let same = TurnOptions::from_output(schema.clone()).with_tools(ToolSet::empty().with_read());
    let hosted = TurnOptions::from_output(schema)
        .with_tools(read_only.clone())
        .with_tools(host_only.clone());

    // Assert
    assert_eq!(options.tools(), &read_only);
    assert_eq!(same, options, "equal options offer the same tools");
    assert_eq!(
        hosted.tools(),
        &host_only,
        "a later set replaces an earlier one"
    );
}

/// Delegates the question about `name.txt`, answers it as the child by
/// reading the file and citing its line, and returns the call's result as
/// the run's output.
struct DelegatingModel;

#[async_trait]
impl Model for DelegatingModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let delegates = request.tools().iter().any(|tool| tool.name() == "delegate");
        let response = match (delegates, request.messages().last()) {
            (true, Some(ModelMessage::ToolResult { content, .. })) => {
                let answer = serde_json::from_str::<serde_json::Value>(content).ok();

                ModelResponse::Output(json!({"answer": answer}))
            }
            (true, _) => ModelResponse::ToolCall(ToolCall::from_json(
                "call_delegate".to_string(),
                "delegate",
                r#"{"question":"Whose name is in name.txt?"}"#,
                None,
            )?),
            (false, Some(ModelMessage::ToolResult { content, .. })) => {
                let found = if content.contains("Ada") {
                    "Ada"
                } else {
                    "nobody"
                };

                // The child miscounts the line by one.
                ModelResponse::Output(json!({
                    "found": true,
                    "locations": [{
                        "path": "name.txt",
                        "line": 2,
                        "quote": format!("The name is {found}."),
                    }],
                    "summary": format!("It is {found}."),
                }))
            }
            (false, _) => ModelResponse::ToolCall(ToolCall::from_json(
                "call_read".to_string(),
                "read",
                r#"{"action":"file","path":"name.txt"}"#,
                None,
            )?),
        };

        Ok(ModelCompletion::from_response(response))
    }
}

#[tokio::test]
async fn external_consumer_delegates_a_question_to_a_read_only_child() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let delegation = ag_harness::Delegation::new()
        .with_max_model_requests(NonZeroU32::MIN.saturating_add(3))
        .with_max_answer_bytes(NonZeroUsize::MIN.saturating_add(255));
    let schema = OutputSchema::new(json!({"type": "object"}))?;
    let options = TurnOptions::from_output(schema.clone()).with_delegation(delegation);
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("name.txt"), "The name is Ada.\n")?;
    let harness = Harness::builder()
        .model(Arc::new(DelegatingModel))
        .context_budget(unbounded_context_budget())
        .repository(repository_fixture::repository_with_host_git(
            directory.path(),
        ))
        .build()?;

    // Act
    let outcome = harness
        .run(
            RunRequest::new("Whose name is it?")
                .output(schema.clone())
                .delegation(delegation),
        )
        .await;

    // Assert
    assert_eq!(delegation.max_model_requests().get(), 4);
    assert_eq!(delegation.max_answer_bytes().get(), 256);
    assert_eq!(options.delegation(), Some(delegation));
    assert_eq!(TurnOptions::from_output(schema).delegation(), None);
    assert_eq!(
        outcome.result?,
        RunOutput::Json(json!({"answer": {
            "locations": [{"line": 1, "path": "name.txt", "quote": "The name is Ada."}],
            "status": "verified",
            "summary": "It is Ada.",
        }}))
    );
    let delegated = outcome
        .report
        .model_requests()
        .iter()
        .filter(|request| {
            request.purpose() == ag_harness::turn::ModelRequestPurpose::Delegated
                && request.delegate_call_id() == Some("call_delegate")
        })
        .count();
    assert_eq!((delegated, outcome.report.model_requests().len()), (2, 4));
    assert!(matches!(
        outcome.report.tool_calls(),
        [ag_harness::turn::ToolActivity::Delegate {
            corrections: 0,
            outcome: ag_harness::turn::DelegateOutcome::Answered,
            verified: true,
            ..
        }]
    ));

    Ok(())
}

/// A [`DelegatingModel`] that reports the provider it is served by and
/// that provider's endpoint.
struct HostedDelegatingModel(&'static str);

#[async_trait]
impl Model for HostedDelegatingModel {
    fn metadata(&self) -> Option<ModelMetadata> {
        ModelMetadata::new(self.0, "delegating").ok()
    }

    fn endpoint(&self) -> Option<String> {
        Some(format!("https://{}.test/v1", self.0))
    }

    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        DelegatingModel.complete(request).await
    }
}

/// A [`DelegatingModel`] of the provider `host` that reports no endpoint.
struct UnlocatedDelegatingModel;

#[async_trait]
impl Model for UnlocatedDelegatingModel {
    fn metadata(&self) -> Option<ModelMetadata> {
        ModelMetadata::new("host", "delegating").ok()
    }

    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        DelegatingModel.complete(request).await
    }
}

#[tokio::test]
async fn external_consumer_names_the_model_of_delegated_children() -> Result<(), Box<dyn Error>> {
    // Arrange
    let unpriced = |id: &str| {
        ModelSpec::new(id)
            .with_profile(ModelProfile::new(1_000_000))
            .with_capabilities(Capabilities::NONE.with_tool_calls(true))
    };
    let spec = |id: &str| unpriced(id).with_pricing(Pricing::new(1_000_000, 1_000_000));
    let catalog = ModelCatalog::builder()
        .model(spec("host/smart"), Arc::new(HostedDelegatingModel("host")))
        .model(spec("host/small"), Arc::new(HostedDelegatingModel("host")))
        .model(
            spec("other/small"),
            Arc::new(HostedDelegatingModel("other")),
        )
        .model(spec("host/unlocated"), Arc::new(UnlocatedDelegatingModel))
        .model(
            unpriced("host/unpriced"),
            Arc::new(HostedDelegatingModel("host")),
        )
        .assign(Role::SMART, ["host/smart"])
        .build()?;
    let catalog = Arc::new(catalog);
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("name.txt"), "The name is Ada.\n")?;
    let builder = || {
        Harness::builder().catalog(Arc::clone(&catalog)).repository(
            repository_fixture::repository_with_host_git(directory.path()),
        )
    };
    let small = catalog.resolve(&ModelId::new("host/small").into())?;
    let mut harness = builder().build()?;

    // Act
    let unnamed = harness.delegate_model().cloned();
    harness.set_delegate_model(&small)?;
    let named = builder()
        .delegate_model_selector(ModelId::new("host/small"))
        .build()?;
    let outcome = named
        .run(
            RunRequest::new("Whose name is it?")
                .output(OutputSchema::new(json!({"type": "object"}))?)
                .delegation(ag_harness::Delegation::new()),
        )
        .await;
    let refused = ["other/small", "host/unlocated", "host/unpriced"].map(|id| {
        builder()
            .delegate_model_selector(ModelId::new(id))
            .build()
            .err()
    });

    // Assert
    assert_eq!(unnamed, None);
    assert_eq!(harness.delegate_model(), named.delegate_model());
    assert_eq!(
        named.delegate_model().map(ModelId::as_str),
        Some("host/small")
    );
    assert!(outcome.result.is_ok());
    let answered = outcome
        .report
        .model_requests()
        .iter()
        .map(|request| request.model().map(ModelId::as_str))
        .collect::<Vec<_>>();
    assert_eq!(
        answered,
        [
            Some("host/smart"),
            Some("host/small"),
            Some("host/small"),
            Some("host/smart"),
        ]
    );
    // Another provider, the session's provider at an unknown endpoint, and
    // a model without a cost under a session model with prices.
    for error in &refused {
        assert!(matches!(
            error
                .as_ref()
                .and_then(|error| error.get_ref().downcast_ref::<HarnessBuildError>()),
            Some(HarnessBuildError::DelegateModelUnsupported { .. })
        ));
    }
    assert!(outcome.report.delegate_model_warning().is_none());

    Ok(())
}

#[test]
fn builder_requires_a_budget_for_a_model_without_a_declared_profile() {
    // Arrange
    let builder = Harness::builder().model(Arc::new(ExternalModel));

    // Act
    let error = builder
        .build()
        .err()
        .expect("an unprofiled model needs an explicit budget");
    let budgeted = Harness::builder()
        .model(Arc::new(ExternalModel))
        .context_budget(unbounded_context_budget())
        .build();

    // Assert
    assert_eq!(error.kind(), ErrorKind::Config);
    assert!(matches!(
        error.get_ref().downcast_ref::<HarnessBuildError>(),
        Some(HarnessBuildError::ContextBudgetRequired)
    ));
    assert!(budgeted.is_ok());
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn builder_derives_the_budget_of_a_cataloged_built_in_model() -> Result<(), Box<dyn Error>> {
    // Arrange
    let client = ModelConfiguration::new(ModelProvider::Qwen, QWEN3_8_FLASH)
        .base_url("https://dashscope.test/v1")
        .client_from_environment(|_| Ok("test-key".to_string()))?;

    // Act
    let harness = Harness::builder().model(Arc::new(client)).build();

    // Assert
    assert!(harness.is_ok());

    Ok(())
}

#[test]
fn external_consumer_selects_a_harness_model_from_a_host_catalog() -> Result<(), Box<dyn Error>> {
    // Arrange
    let vision = Capabilities::NONE
        .with_image_input(true)
        .with_tool_calls(true);
    let catalog = ModelCatalog::builder()
        .model(
            ModelSpec::new("host/text").with_profile(unbounded_model_profile()),
            Arc::new(ExternalModel),
        )
        .model(
            ModelSpec::new(ModelId::new("host/vision"))
                .with_profile(unbounded_model_profile())
                .with_capabilities(vision)
                .with_pricing(Pricing::new(1_000_000, 4_000_000).with_cache_read(100_000)),
            Arc::new(ExternalModel),
        )
        .assign(Role::SMART, ["host/text", "host/vision"])
        .assign(Role::new("review"), ["host/text"])
        .build()?;
    let selector = ModelSelector::Require {
        needs: Capabilities::NONE.with_image_input(true),
        role: Role::SMART,
    };

    // Act
    let handle = catalog.resolve(&selector)?;
    let harness = Harness::builder()
        .catalog(Arc::new(catalog))
        .model_selector(selector)
        .build();

    // Assert
    assert_eq!(handle.id().as_str(), "host/vision");
    assert!(handle.context_budget().is_some());
    let pricing = handle.spec().pricing().ok_or("priced model")?;
    assert_eq!(pricing.source(), PricingSource::Host);
    assert_eq!(pricing.cost_tier(), CostTier::Standard);
    assert!(harness.is_ok());

    Ok(())
}

#[test]
fn external_consumer_names_the_summary_model_of_a_registered_harness() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let catalog = ModelCatalog::builder()
        .model(
            ModelSpec::new("host/text").with_profile(unbounded_model_profile()),
            Arc::new(ExternalModel),
        )
        .model(
            ModelSpec::new("host/summary")
                .with_capabilities(Capabilities::NONE.with_structured_output(true)),
            Arc::new(ExternalModel),
        )
        .model(ModelSpec::new("host/plain"), Arc::new(ExternalModel))
        .build()?;
    let entry = |id: &str| catalog.resolve(&ModelSelector::Id(ModelId::new(id)));
    let mut registry = ModelRegistry::new();
    registry.register_catalog_entry(&entry("host/text")?, "host-1")?;

    let mut harness = Harness::from_registry(&registry, "host/text")?;

    // Act
    let summarizing = harness.set_summary_model(&entry("host/summary")?);
    let unsupported = harness.set_summary_model(&entry("host/plain")?);

    // Assert
    assert!(summarizing.is_ok());
    assert!(matches!(
        unsupported.err().map(|error| error.kind()),
        Some(ErrorKind::Config)
    ));
    assert_eq!(
        harness.summary_model().map(ModelId::as_str),
        Some("host/summary")
    );

    Ok(())
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn external_consumer_reads_built_in_specs_by_role_defaults() {
    // Arrange
    let environment = |name: &str| match name {
        "DASHSCOPE_API_KEY" => Ok("test-key".to_string()),
        "DASHSCOPE_BASE_URL" => Ok("https://dashscope.test/v1".to_string()),
        _ => Err(std::env::VarError::NotPresent),
    };

    // Act
    let catalog = ModelCatalog::from_environment_with(environment);

    // Assert
    let catalog = catalog.expect("Qwen environment should catalog");
    let cheap = catalog
        .resolve(&ModelSelector::Role(Role::CHEAP))
        .expect("Qwen serves the cheap role");
    assert_eq!(
        cheap.id(),
        &ModelId::cataloged(ModelProvider::Qwen, QWEN3_8_FLASH)
    );
    assert_eq!(
        cheap.spec().pricing().map(Pricing::cost_tier),
        Some(CostTier::Cheap)
    );
    assert!(matches!(
        catalog.resolve(&ModelSelector::Id(ModelId::new("openai/gpt-6-luna"))),
        Err(CatalogError::UnknownModel { .. })
    ));
}

#[test]
fn completion_metadata_shares_router_type_and_storage_format() {
    // Arrange
    let metadata = CompletionMetadata::new("stop")
        .with_response_id(Some("response-1".to_string()))
        .with_response_model(Some("provider-model".to_string()))
        .with_usage(Some(
            CompletionUsage::default()
                .with_cache_hit_tokens(Some(3))
                .with_input_tokens(Some(5))
                .with_output_tokens(Some(2))
                .with_total_tokens(Some(7)),
        ));
    let router_metadata: ag_router::CompletionMetadata = metadata.clone();

    // Act
    let encoded = serde_json::to_value(&router_metadata).expect("metadata serializes");
    let decoded: CompletionMetadata =
        serde_json::from_value(encoded.clone()).expect("metadata deserializes");

    // Assert
    assert_eq!(decoded, metadata);
    assert_eq!(
        encoded,
        json!({
            "finish_reason": "stop",
            "response_id": "response-1",
            "response_model": "provider-model",
            "system_fingerprint": null,
            "usage": {
                "cache_hit": 3,
                "cache_miss": null,
                "input": 5,
                "output": 2,
                "reasoning": null,
                "total": 7
            }
        })
    );
}

#[async_trait]
impl Model for ExternalMetadataModel {
    fn metadata(&self) -> Option<ModelMetadata> {
        ModelMetadata::new("external_provider", "external-model").ok()
    }

    async fn complete(&self, _request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let usage = CompletionUsage::default()
            .with_input_tokens(Some(4))
            .with_output_tokens(Some(2))
            .with_total_tokens(Some(6));
        let metadata = CompletionMetadata::new("stop")
            .with_response_id(Some("external-response".to_string()))
            .with_response_model(Some("external-model".to_string()))
            .with_usage(Some(usage));

        Ok(ModelCompletion::new(
            metadata,
            ModelResponse::Output(json!({ "name": "Ada" })),
        ))
    }
}

#[cfg(feature = "otel")]
fn assert_observer<Observer: ag_harness::lifecycle::LifecycleObserver>(_observer: Observer) {}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn external_consumer_configures_every_catalog_provider() {
    // Arrange and Act
    let model = |provider: &ModelProvider| {
        provider
            .known_models()
            .first()
            .copied()
            .unwrap_or("served-model")
    };
    let sign_in = tempfile::tempdir().expect("temporary directory");
    let auth_file = sign_in.path().join("chatgpt.json");
    ChatGptCredentials {
        access_token: "access".to_string(),
        client_id: "oaiapp_test".to_string(),
        email: None,
        expires_at: u64::MAX,
        ext_agent_host_id: "urn:uuid:host".to_string(),
        id_token: String::new(),
        refresh_token: "refresh".to_string(),
        scopes: vec!["chatgpt.tokens.use.direct".to_string()],
    }
    .save(&auth_file)
    .expect("credentials should save");
    let auth_file = auth_file.to_string_lossy().into_owned();
    let providers = ModelProvider::all()
        .iter()
        .filter(|provider| provider.is_enabled())
        .collect::<Vec<_>>();
    let clients = providers
        .iter()
        .map(|provider| {
            ModelConfiguration::new(**provider, model(provider))
                .base_url("https://models.example/v1")
                .client_from_environment(|name| {
                    if name == "CHATGPT_AUTH_FILE" {
                        Ok(auth_file.clone())
                    } else if name == provider.api_key_environment() {
                        Ok("test-key".to_string())
                    } else {
                        // A provider's other settings keep their defaults.
                        Err(std::env::VarError::NotPresent)
                    }
                })
                .expect("catalog provider should construct a client")
        })
        .collect::<Vec<_>>();

    // Assert
    assert!(providers.len() >= 6);
    for (client, provider) in clients.iter().zip(providers) {
        assert_eq!(client.metadata().model(), model(provider));
    }
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn external_consumer_configures_a_local_server_from_the_environment() {
    // Arrange
    let environment = |name: &str| match name {
        "OPENAI_COMPATIBLE_CONTEXT_WINDOW" => Ok("40960".to_string()),
        _ => Err(std::env::VarError::NotPresent),
    };

    // Act
    let client = ModelConfiguration::new(ModelProvider::OpenAiCompatible, "qwen3:latest")
        .client_from_environment(environment)
        .expect("Ollama defaults need no key or endpoint");
    let profile = ModelProvider::OpenAiCompatible
        .declared_profile("qwen3:latest", environment)
        .expect("declared window should be valid")
        .expect("OpenAI-compatible models declare their profile");
    let reported = ModelProvider::OpenAiCompatible
        .reported_profile(
            |_| Err(std::env::VarError::NotPresent),
            ag_harness::provider::RunningModel::listed(1_048_576, Some(4096)),
        )
        .expect("reported window should be valid")
        .expect("OpenAI-compatible models take the reported window");

    // Assert
    assert_eq!(client.metadata().model(), "qwen3:latest");
    assert_eq!(profile.context_window_tokens(), 40_960);
    assert_eq!(reported.context_window_tokens(), 1_048_576);
    assert_eq!(
        ModelProvider::OpenAiCompatible.default_base_url(),
        Some("http://127.0.0.1:11434/v1")
    );
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn external_consumer_picks_a_cheap_cataloged_model() {
    // Arrange
    let cataloged = ModelProvider::all().iter().flat_map(|provider| {
        provider
            .known_models()
            .iter()
            .map(move |model| (*provider, *model))
    });

    // Act
    let cheap = cataloged
        .filter(|(provider, model)| provider.cost_tier(model) == Some(CostTier::Cheap))
        .find(|(provider, model)| !provider.trains_on_prompts(model));

    // Assert
    assert_eq!(cheap, Some((ModelProvider::Qwen, QWEN_PLUS)));
    assert_eq!(
        ModelProvider::Qwen.cost_tier(QWEN3_8_FLASH),
        Some(CostTier::Cheap)
    );
    assert_eq!(CostTier::Cheap.as_str(), "cheap");
}

#[cfg(feature = "otel")]
#[test]
fn external_consumer_constructs_lifecycle_trace_observer() {
    // Arrange & Act
    let observer = LifecycleTraceObserver::new();

    // Assert
    assert_observer(observer);
}

fn request() -> Result<ModelRequest, OutputSchemaError> {
    Ok(ModelRequest::new("extract the name", extraction_schema()?))
}

fn extraction_schema() -> Result<OutputSchema, OutputSchemaError> {
    OutputSchema::new(json!({
        "type": "object",
        "properties": {"name": {"type": "string"}},
        "required": ["name"]
    }))
}

#[tokio::test]
async fn external_response_only_provider_implements_model() -> Result<(), Box<dyn Error>> {
    // Arrange
    fn assert_model<ModelType: Model>() {}
    let model = ExternalModel;

    // Act
    let completion = model.complete(request()?).await?;

    // Assert
    assert_model::<ExternalModel>();
    assert_eq!(completion.output(), Some(&json!({ "name": "Ada" })));
    assert!(completion.metadata().is_none());

    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn external_consumer_creates_and_reopens_persistent_session() -> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let harness = Harness::new(ExternalModel, unbounded_context_budget())
        .database(directory.path().join("harness.db"));

    let builder: SessionBuilder = harness
        .session("external-session", extraction_schema()?)
        .system_prompt("Extract names");

    // Act
    drop(harness);
    let mut session: Session = tokio::spawn(builder.create()).await??;
    let first = tokio::spawn(async move { session.send("Ada").await }).await??;
    let harness = Harness::new(ExternalModel, unbounded_context_budget())
        .database(directory.path().join("harness.db"));
    let mut reopened: Session = harness.resume("external-session").await?;
    drop(harness);
    let (id, second) = tokio::spawn(async move {
        let outcome = reopened.send("Recall").await?;

        Ok::<_, SessionError>((reopened.id().to_string(), outcome))
    })
    .await??;

    // Assert
    assert_eq!(first.output(), &json!({ "name": "Ada" }));
    assert_eq!(id, "external-session");
    assert_eq!(second.output(), first.output());

    Ok(())
}

/// [`ExternalModel`] declaring a 20,000-token context window.
struct WindowedModel;

#[async_trait]
impl Model for WindowedModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        ExternalModel.complete(request).await
    }

    fn profile(&self) -> Option<ModelProfile> {
        Some(ModelProfile::new(20_000).with_reserved_tokens(1_000))
    }
}

/// Sends `turns` 4,000-byte inputs and returns the history activity of each.
async fn send_large_turns(
    harness: Harness,
    turns: usize,
) -> Result<Vec<ag_harness::turn::HistoryActivity>, Box<dyn Error>> {
    let mut session = harness
        .store(Arc::new(MemoryStore::new()))
        .session("history", request()?.output().clone())
        .create()
        .await?;
    let mut activity = Vec::with_capacity(turns);
    for turn in 0..turns {
        let input = format!("{turn:04}{}", "a".repeat(3_996));
        activity.push(session.send(input).await?.report().history());
    }

    Ok(activity)
}

#[tokio::test]
async fn declared_context_window_bounds_replayed_history_within_each_request()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let windowed = Harness::builder().model(Arc::new(WindowedModel)).build()?;
    let unprofiled = Harness::new(ExternalModel, unbounded_context_budget());

    // Act
    let windowed = send_large_turns(windowed, 20).await?;
    let unprofiled = send_large_turns(unprofiled, 20).await?;

    // Assert
    // The window's byte limit drops older turns before the history outgrows
    // a request, so no turn needs weight-based eviction; without a window,
    // the 256 KiB default replays every earlier turn.
    assert!(windowed.iter().all(|history| history.evicted_turns() == 0));
    let last = windowed.last().expect("windowed turns").replayed_turns();
    assert!((1..19).contains(&last), "{last}");
    assert_eq!(
        unprofiled
            .last()
            .expect("unprofiled turns")
            .replayed_turns(),
        19
    );

    Ok(())
}

#[tokio::test]
async fn durable_session_requires_explicit_storage() -> Result<(), Box<dyn Error>> {
    // Arrange
    let harness = Harness::new(ExternalModel, unbounded_context_budget());

    // Act
    let error = harness
        .session("external-session", extraction_schema()?)
        .create()
        .await
        .err()
        .expect("missing storage should fail");

    // Assert
    assert!(matches!(error, SessionError::StorageRequired));

    Ok(())
}

#[test]
fn compound_session_error_exposes_turn_and_persistence_failures() {
    // Arrange
    let error = SessionError::TurnPersistence {
        turn: TurnError::Model(ModelError::InvalidResponse),
        persistence: Box::new(SessionError::StorageRequired),
    };

    // Act and Assert
    assert!(matches!(
        error,
        SessionError::TurnPersistence {
            turn: TurnError::Model(ModelError::InvalidResponse),
            persistence,
        } if matches!(*persistence, SessionError::StorageRequired)
    ));
}

#[test]
fn ownership_lost_session_error_exposes_the_turn_identity() {
    // Arrange
    let error = SessionError::OwnershipLost {
        id: "session-a".to_string(),
        turn_position: 2,
    };

    // Act and Assert
    assert!(matches!(
        error,
        SessionError::OwnershipLost {
            ref id,
            turn_position: 2,
        } if id == "session-a"
    ));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn session_info_exposes_stored_model_identity() -> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let database = directory.path().join("harness.db");
    let harness =
        Harness::new(ExternalMetadataModel, unbounded_context_budget()).database(&database);
    let session = harness
        .session("external-session", extraction_schema()?)
        .create()
        .await?;
    drop(session);

    // Act
    let info = SessionInfo::load(&database, "external-session").await?;

    // Assert
    assert_eq!(info.provider(), Some("external_provider"));
    assert_eq!(info.model(), Some("external-model"));

    Ok(())
}

#[tokio::test]
async fn external_provider_constructs_metadata_completion_through_dynamic_dispatch()
-> Result<(), Box<dyn Error>> {
    // Arrange
    fn assert_model<ModelType: Model>() {}
    let model: Box<dyn Model> = Box::new(ExternalMetadataModel);

    // Act
    let configured_metadata = model
        .metadata()
        .expect("external provider should expose configured identity");
    let completion = model.complete(request()?).await?;

    // Assert
    assert_model::<ExternalMetadataModel>();
    assert_eq!(configured_metadata.provider(), "external_provider");
    assert_eq!(configured_metadata.model(), "external-model");
    assert_eq!(
        completion.response().output(),
        Some(&json!({ "name": "Ada" }))
    );
    assert_eq!(
        completion
            .metadata()
            .expect("completion should include metadata")
            .response_id(),
        Some("external-response")
    );
    assert_eq!(
        completion
            .metadata()
            .expect("completion should include metadata")
            .usage()
            .and_then(|usage| usage.total_tokens()),
        Some(6)
    );

    Ok(())
}

#[tokio::test]
async fn external_metadata_provider_reaches_harness_lifecycle() -> Result<(), Box<dyn Error>> {
    // Arrange
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed_events = Arc::clone(&events);
    let harness = Harness::new(ExternalMetadataModel, unbounded_context_budget())
        .with_lifecycle_observer(move |event| {
            observed_events
                .lock()
                .expect("event recorder should not be poisoned")
                .push(event);
        });

    // Act
    let output = harness
        .run_once("extract the name", extraction_schema()?)
        .await?;

    // Assert
    assert_eq!(output.output(), &json!({ "name": "Ada" }));
    let events = events
        .lock()
        .expect("event recorder should not be poisoned");
    assert!(events.iter().any(|event| matches!(
        event.kind(),
        LifecycleEventKind::ModelRequestStarted {
            model: Some(model),
            ..
        } if model.provider() == "external_provider" && model.model() == "external-model"
    )));
    assert!(events.iter().any(|event| matches!(
        event.kind(),
        LifecycleEventKind::ModelRequestCompleted {
            completion: Some(metadata),
            ..
        } if metadata.response_id() == Some("external-response")
            && metadata.usage().and_then(|usage| usage.total_tokens()) == Some(6)
    )));

    Ok(())
}

#[cfg(feature = "otel")]
#[tokio::test]
async fn external_observer_set_fans_out_lifecycle_events() -> Result<(), Box<dyn Error>> {
    // Arrange
    let first_events = Arc::new(Mutex::new(Vec::new()));
    let observed_first_events = Arc::clone(&first_events);
    let second_events = Arc::new(Mutex::new(Vec::new()));
    let observed_second_events = Arc::clone(&second_events);
    let observers = LifecycleObserverSet::new(move |event| {
        observed_first_events
            .lock()
            .expect("first event recorder should not be poisoned")
            .push(event);
    })
    .with_observer(move |event| {
        observed_second_events
            .lock()
            .expect("second event recorder should not be poisoned")
            .push(event);
    })
    .with_observer(LifecycleMetrics::new());
    let harness = Harness::new(ExternalMetadataModel, unbounded_context_budget())
        .with_lifecycle_observer(observers);

    // Act
    let output = harness
        .run_once("extract the name", extraction_schema()?)
        .await?;

    // Assert
    assert_eq!(output.output(), &json!({ "name": "Ada" }));
    let first_events = first_events
        .lock()
        .expect("first event recorder should not be poisoned");
    let second_events = second_events
        .lock()
        .expect("second event recorder should not be poisoned");
    assert!(!first_events.is_empty());
    assert_eq!(*first_events, *second_events);

    Ok(())
}

/// Requests the same `read` of `name.txt` on every response.
struct LoopingReadModel;

#[async_trait]
impl Model for LoopingReadModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let call = ToolCall::from_json(
            format!("read-{}", request.messages().len()),
            "read",
            r#"{"path":"name.txt"}"#,
            None,
        )?;

        Ok(ModelCompletion::from_response(ModelResponse::ToolCall(
            call,
        )))
    }
}

#[tokio::test]
async fn external_consumer_observes_a_repeated_call_nudge_then_stop() -> Result<(), Box<dyn Error>>
{
    // Arrange
    let events = Arc::new(Mutex::new(Vec::new()));
    let observed = Arc::clone(&events);
    let directory = tempfile::tempdir()?;
    let harness = Harness::new(LoopingReadModel, unbounded_context_budget())
        .repository(repository_fixture::repository_with_host_git(
            directory.path(),
        ))
        .file_system(NameFileSystem)
        .tools(ToolSet::empty().with_read())
        .with_lifecycle_observer(move |event: ag_harness::lifecycle::LifecycleEvent| {
            if let LifecycleEventKind::ToolCallsRepeated {
                repeats, stopped, ..
            } = event.kind()
            {
                observed
                    .lock()
                    .expect("event recorder should not be poisoned")
                    .push((*repeats, *stopped));
            }
        });

    // Act
    let result = harness
        .run_once("Read the name", extraction_schema()?)
        .await;

    // Assert
    assert!(matches!(
        result,
        Err(TurnError::RepeatedToolCalls { repeats: 5, ref tool, .. }) if tool == "read"
    ));
    assert_eq!(
        *events
            .lock()
            .expect("event recorder should not be poisoned"),
        [(3, false), (5, true)]
    );

    Ok(())
}

/// Serves the same 200 lines for every file.
struct NotesFileSystem;

#[async_trait]
impl FileSystem for NotesFileSystem {
    async fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        Ok(path.to_path_buf())
    }

    async fn open_beneath(
        &self,
        _root: &Path,
        _path: &Path,
    ) -> io::Result<Box<dyn AsyncRead + Send + Unpin>> {
        let content: Vec<u8> = (0..200)
            .flat_map(|line| format!("line {line} of the notes\n").into_bytes())
            .collect();

        Ok(Box::new(Cursor::new(content)))
    }

    async fn replace_beneath(
        &self,
        _root: &Path,
        _path: &Path,
        _expected: Option<Vec<u8>>,
        _content: Vec<u8>,
    ) -> io::Result<()> {
        Err(io::Error::other("read-only fixture"))
    }
}

/// Reads the same eight files in turn, again and again, and never answers:
/// its task needs more than its 12,000-token window holds.
#[derive(Default)]
struct RereadingModel {
    /// Requests answered so far.
    requests: AtomicUsize,
}

#[async_trait]
impl Model for RereadingModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let requests = self.requests.fetch_add(1, Ordering::SeqCst);
        let call = ToolCall::from_json(
            format!("read-{requests}"),
            "read",
            &json!({"path": format!("anchor_{}.txt", requests % 8)}).to_string(),
            None,
        )?;

        Ok(ModelCompletion::from_response(ModelResponse::ToolCall(
            call,
        )))
    }

    fn profile(&self) -> Option<ModelProfile> {
        Some(ModelProfile::new(12_000))
    }
}

#[tokio::test]
async fn external_consumer_observes_a_turn_stopped_for_refetching_removed_results()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let model = Arc::new(RereadingModel::default());
    let directory = tempfile::tempdir()?;
    let harness = Harness::builder()
        .model(Arc::clone(&model) as Arc<dyn Model>)
        .build()?
        .repository(repository_fixture::repository_with_host_git(
            directory.path(),
        ))
        .file_system(NotesFileSystem)
        .tools(ToolSet::empty().with_read());

    // Act
    let result = harness
        .run_once("Review the anchor", extraction_schema()?)
        .await;

    // Assert
    let error = result.expect_err("the fifth fetch of the removed result fails the turn");
    assert!(matches!(
        error,
        TurnError::RemovedResultsRefetched { fetches: 5, ref tool, .. } if tool == "read"
    ));
    assert_eq!(error.kind(), ErrorKind::Repetition);
    assert!(
        error
            .to_string()
            .starts_with("the task does not fit the model's context window")
    );
    let requests = model.requests.load(Ordering::SeqCst);
    assert!(requests <= 64, "{requests} requests");

    Ok(())
}

#[cfg(feature = "sqlite")]
struct FailingAfterWriteModel;

#[cfg(feature = "sqlite")]
#[async_trait]
impl Model for FailingAfterWriteModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        match request.messages().last() {
            Some(ModelMessage::User(prompt)) if prompt == "write" => Ok(
                ModelCompletion::from_response(ModelResponse::ToolCall(ToolCall::from_json(
                    "write-name".to_string(), "write",
                    &json!({"path": "name.txt", "patch": "--- /dev/null\n+++ b/name.txt\n@@ -0,0 +1 @@\n+Ada\n"}).to_string(), None,
                )?)),
            ),
            _ => Err(ModelError::InvalidResponse),
        }
    }
}

#[cfg(feature = "sqlite")]
#[derive(Clone)]
struct NativeRootFileSystem {
    native_root: PathBuf,
    physical_root: PathBuf,
}

#[cfg(feature = "sqlite")]
#[async_trait]
impl FileSystem for NativeRootFileSystem {
    async fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        assert_eq!(path, self.physical_root);

        Ok(self.native_root.clone())
    }

    async fn open_beneath(
        &self,
        root: &Path,
        path: &Path,
    ) -> io::Result<Box<dyn AsyncRead + Send + Unpin>> {
        assert_eq!(root, self.native_root);

        LocalFileSystem
            .open_beneath(&self.physical_root, path)
            .await
    }

    async fn replace_beneath(
        &self,
        root: &Path,
        path: &Path,
        expected: Option<Vec<u8>>,
        content: Vec<u8>,
    ) -> io::Result<()> {
        assert_eq!(root, self.native_root);

        LocalFileSystem
            .replace_beneath(&self.physical_root, path, expected, content)
            .await
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn applied_write_survives_model_failure_and_session_reopen() -> Result<(), Box<dyn Error>> {
    for memory in [false, true] {
        // Arrange
        let directory = tempfile::tempdir()?;
        let root = directory.path().canonicalize()?;
        let native_root = root.join(OsString::from_vec(b"host-private-\xff".to_vec()));
        let file_system = NativeRootFileSystem {
            native_root: native_root.clone(),
            physical_root: root.clone(),
        };
        let repository = repository_fixture::repository_with_host_git(&root);
        let store = Arc::new(MemoryStore::new());
        let harness = Harness::new(FailingAfterWriteModel, unbounded_context_budget())
            .database(directory.path().join("harness.db"))
            .repository(repository)
            .file_system(file_system)
            .tools(ToolSet::empty().with_write());
        let harness = if memory {
            harness.store(store.clone())
        } else {
            harness
        };
        let mut session = harness
            .session("write-failure", extraction_schema()?)
            .create()
            .await?;

        // Act
        let error = session
            .send("write")
            .await
            .expect_err("model must fail after writing");
        let before = session.writes().await?;
        drop(session);
        drop(harness);
        // Inspection works without the original filesystem or a configured
        // repository.
        let inspector = Harness::new(ExternalModel, unbounded_context_budget())
            .database(directory.path().join("harness.db"));
        let inspector = if memory {
            inspector.store(store)
        } else {
            inspector
        };
        let reopened = inspector.resume("write-failure").await?;
        let after = reopened.writes().await?;

        // Assert
        assert!(matches!(
            error,
            SessionError::Turn(TurnError::Model(ModelError::InvalidResponse))
        ));
        assert_eq!(std::fs::read(root.join("name.txt"))?, b"Ada\n");
        assert_eq!(before, after);
        assert_eq!(after.len(), 1);
        assert_eq!(after[0].status, WriteStatus::Applied);
        assert_eq!(after[0].repository_root, native_root);
        assert_eq!(after[0].path, "name.txt");
        assert_eq!(after[0].call_id, "write-name");
        assert_eq!(after[0].expected_hash, None);
        assert_eq!(after[0].resulting_hash.len(), 64);
    }
    Ok(())
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn explicit_options_support_both_entry_points_and_retain_history_after_revocation()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let requests = Arc::new(Mutex::new(Vec::new()));
    let model = ExternalToolModel {
        batched: false,
        requests: Arc::clone(&requests),
    };
    let directory = tempfile::tempdir()?;
    let harness = Harness::new(model, unbounded_context_budget())
        .context_summaries(ContextSummaryPolicy::Enabled)
        .database(directory.path().join("options.db"))
        .repository(repository_fixture::repository_with_host_git(
            directory.path(),
        ))
        .file_system(NameFileSystem);
    let schema = extraction_schema()?;
    let options = TurnOptions::from_output(schema.clone()).with_tools(ToolSet::empty().with_read());

    // Act
    let once = harness.turn("Read the name", options.clone()).await?;
    let mut session = harness.session("options", schema.clone()).create().await?;
    let durable = session
        .turn("Read the name")
        .options(options.clone())
        .await?;
    let denied = TurnOptions::from_output(schema.clone());
    let recalled = session.turn("Recall the name").options(denied).await?;

    // Assert
    assert_eq!(once.output(), durable.output());
    assert_eq!(recalled.output(), &json!({"name":"Ada"}));
    assert_eq!(recalled.report().tool_calls().len(), 0);
    assert_eq!(recalled.report().history().replayed_turns(), 1);
    assert_eq!(recalled.report().history().evicted_turns(), 0);
    assert_eq!(
        once.report().history(),
        ag_harness::turn::HistoryActivity::default()
    );
    assert_eq!(once.report().output_corrections(), 0);
    assert_eq!(once.report().malformed_tool_calls(), 0);
    assert_eq!(once.report().repaired_tool_calls(), []);
    assert_eq!(once.report().repetition_nudges(), 0);
    assert_eq!(once.report().context_overflow_recoveries(), 0);
    assert_eq!(once.report().context_summary_failures(), 0);
    let context = once.report().model_requests()[0].context();
    assert_eq!(context, ag_harness::turn::ContextActivity::default());
    assert_eq!(
        (
            context.elided_results(),
            context.cleared_reasoning(),
            context.shrunk_write_calls(),
            context.dropped_history_turns(),
            context.truncated_results(),
            context.dropped_tool_calls(),
            context.shrunk_latest_write_calls(),
            context.superseded_results(),
            context.summarized_tool_calls(),
        ),
        (0, 0, 0, 0, 0, 0, 0, 0, 0)
    );
    let first_request = &once.report().model_requests()[0];
    assert_eq!(
        first_request.purpose(),
        ag_harness::turn::ModelRequestPurpose::Turn
    );
    assert_eq!(
        (
            ContextSummaryTrigger::Proactive.as_str(),
            ContextSummaryErrorType::Rejected.as_str()
        ),
        ("proactive", "context_summary_rejected")
    );
    assert!(first_request.estimated_weight() > 0);
    assert_eq!(first_request.calibrated_weight(), None);
    let repeated: ag_harness::turn::ToolActivity = serde_json::from_value(json!({
        "ReadRepeated": {
            "action": "file",
            "duration": {"secs": 0, "nanos": 0},
            "summary": "name.txt",
        }
    }))?;
    assert_eq!((repeated.name(), repeated.path()), ("read", "name.txt"));
    assert_eq!(options.schema(), Some(&schema));
    assert_eq!(options.tools().names().collect::<Vec<_>>(), ["read"]);
    let requests = requests
        .lock()
        .map_err(|_| io::Error::other("requests lock poisoned"))?;
    assert!(requests.last().expect("last request").iter().any(|message| matches!(message, ModelMessage::ToolResult { content, .. } if content.contains("Ada"))));

    Ok(())
}

#[cfg(feature = "sqlite")]
struct ExternalComparisonModel;

#[cfg(feature = "sqlite")]
#[async_trait]
impl Model for ExternalComparisonModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        let response = if matches!(request.messages().last(), Some(ModelMessage::User(_))) {
            ModelResponse::ToolCall(ToolCall::from_json(
                "base-file".into(),
                "read",
                r#"{"action":"show","side":"base","path":"Cargo.toml"}"#,
                None,
            )?)
        } else {
            let Some(ModelMessage::ToolResult { content, .. }) = request.messages().last() else {
                return Err(ModelError::InvalidResponse);
            };
            let result: serde_json::Value =
                serde_json::from_str(content).map_err(ModelError::request)?;
            assert!(
                result["content"]
                    .as_str()
                    .is_some_and(|content| content.contains("name = \"ag-harness\""))
            );
            assert!(
                request.tools()[0].description().contains(
                    result["comparison_base"]
                        .as_str()
                        .ok_or(ModelError::InvalidResponse)?
                )
            );
            ModelResponse::Output(json!({"name":result["comparison_base"]}))
        };

        Ok(ModelCompletion::from_response(response))
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn host_comparison_api_supports_both_entry_points_and_nested_scope()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let repository =
        repository_fixture::repository_with_host_git(Path::new(env!("CARGO_MANIFEST_DIR")));
    let base = ComparisonBase::resolve(&repository, "HEAD").await?;
    let validated = ComparisonBase::validate(&repository, base.oid()).await?;
    let directory = tempfile::tempdir()?;
    let harness = Harness::new(ExternalComparisonModel, unbounded_context_budget())
        .repository(repository)
        .database(directory.path().join("comparison.db"));
    let options = TurnOptions::from_output(extraction_schema()?)
        .with_tools(ToolSet::empty().with_read())
        .with_comparison_base(base.clone());
    let run_request = RunRequest::new("inspect base")
        .output(extraction_schema()?)
        .tools(ToolSet::empty().with_read())
        .comparison_base(base.clone());

    // Act
    let once = harness.turn("inspect base", options.clone()).await?;
    let mut session = harness
        .session("comparison", extraction_schema()?)
        .create()
        .await?;
    let durable = session.turn("inspect base").options(options).await?;
    let run = harness.run(run_request).await.result?;

    // Assert
    assert_eq!(base, validated);
    assert_eq!(once.output(), &json!({"name":base.oid()}));
    assert_eq!(durable.output(), once.output());
    assert_eq!(run, RunOutput::Json(once.output().clone()));

    Ok(())
}

struct ImageEchoModel {
    calls: Arc<Mutex<usize>>,
    messages: Arc<Mutex<Vec<Vec<ModelMessage>>>>,
}

#[async_trait]
impl Model for ImageEchoModel {
    fn validate_input(&self, _input: &TurnInput) -> Result<(), ModelError> {
        Ok(())
    }

    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        *self.calls.lock().map_err(poisoned)? += 1;
        self.messages
            .lock()
            .map_err(poisoned)?
            .push(request.messages().to_vec());

        Ok(ModelCompletion::from_response(ModelResponse::Output(
            json!({ "name": request.prompt() }),
        )))
    }
}

fn poisoned<Guard>(_error: std::sync::PoisonError<Guard>) -> ModelError {
    ModelError::request(io::Error::other("image model state poisoned"))
}

fn external_image_input(payload: &[u8]) -> Result<TurnInput, TurnInputError> {
    let png = ImageContent::new(
        ImageMediaType::Png,
        [
            [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A].as_slice(),
            payload,
        ]
        .concat(),
    )?;

    TurnInput::from_blocks(vec![
        InputBlock::Text("look at".to_string()),
        InputBlock::Image(png),
        InputBlock::Text("this image".to_string()),
    ])
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn ordered_image_input_round_trips_through_sqlite_reopen() -> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let messages = Arc::new(Mutex::new(Vec::new()));
    let harness = Harness::new(
        ImageEchoModel {
            calls: Arc::default(),
            messages: Arc::clone(&messages),
        },
        unbounded_context_budget(),
    )
    .database(directory.path().join("images.db"));
    let mut session = harness
        .session("images", extraction_schema()?)
        .create()
        .await?;
    let input = external_image_input(b"payload")?;

    // Act
    session.send(input.clone()).await?;
    drop(session);
    drop(harness);
    let reopened_messages = Arc::new(Mutex::new(Vec::new()));
    let harness = Harness::new(
        ImageEchoModel {
            calls: Arc::default(),
            messages: Arc::clone(&reopened_messages),
        },
        unbounded_context_budget(),
    )
    .database(directory.path().join("images.db"));
    let mut reopened = harness.resume("images").await?;
    reopened.send("recall").await?;

    // Assert
    let sent = messages.lock().expect("messages");
    assert_eq!(
        sent[0].last(),
        Some(&ModelMessage::UserInput(input.clone()))
    );
    let replayed = reopened_messages.lock().expect("replayed");
    assert!(
        replayed[0].contains(&ModelMessage::UserInput(input)),
        "reopened history must preserve image blocks and their order"
    );

    Ok(())
}

#[tokio::test]
async fn image_input_beyond_the_context_budget_is_rejected_before_acquisition()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let store = MemoryStore::new();
    let calls = Arc::new(Mutex::new(0));
    let messages = Arc::new(Mutex::new(Vec::new()));
    let budget = ContextBudget::new(NonZeroU64::new(128).ok_or("budget")?);
    let harness = Harness::new(
        ImageEchoModel {
            calls: Arc::clone(&calls),
            messages: Arc::clone(&messages),
        },
        budget,
    )
    .store(Arc::new(store.clone()));
    let mut session = harness
        .session("budget", extraction_schema()?)
        .create()
        .await?;
    let oversized = external_image_input(&[0; 512])?;
    let retained = external_image_input(b"payload")?;

    // Act
    let rejected = session.send(oversized).await;
    session.send(retained.clone()).await?;
    session.send("recall").await?;

    // Assert
    assert!(
        matches!(
            rejected,
            Err(SessionError::Turn(TurnError::ContextBudgetExceeded {
                budget: 128,
                ..
            }))
        ),
        "an image that cannot fit the context budget must fail loudly"
    );
    assert_eq!(*calls.lock().expect("calls"), 2);
    assert_eq!(
        session.transcript(TurnRange::All).await?.len(),
        2,
        "rejected image input must not reserve or persist a turn"
    );
    assert!(
        messages.lock().expect("messages")[1].contains(&ModelMessage::UserInput(retained)),
        "an image inside the budget must reach the follow-up request"
    );

    Ok(())
}

#[tokio::test]
async fn image_input_beyond_the_history_budget_is_rejected_before_acquisition()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let store = MemoryStore::new();
    let calls = Arc::new(Mutex::new(0));
    let messages = Arc::new(Mutex::new(Vec::new()));
    let harness = Harness::new(
        ImageEchoModel {
            calls: Arc::clone(&calls),
            messages: Arc::clone(&messages),
        },
        unbounded_context_budget(),
    )
    .store(Arc::new(store.clone()))
    .max_history_bytes(NonZeroUsize::new(512).ok_or("budget")?);
    let mut session = harness
        .session("history", extraction_schema()?)
        .create()
        .await?;
    let oversized = external_image_input(&[0; 512])?;
    let retained = external_image_input(b"payload")?;

    // Act
    let rejected = session.send(oversized).await;
    session.send(retained.clone()).await?;
    session.send("recall").await?;

    // Assert
    assert!(
        matches!(
            rejected,
            Err(SessionError::ImageInputExceedsHistory {
                max_history_bytes: 512,
                ..
            })
        ),
        "an image the history budget would evict immediately must fail loudly"
    );
    assert_eq!(*calls.lock().expect("calls"), 2);
    assert_eq!(
        session.transcript(TurnRange::All).await?.len(),
        2,
        "rejected image input must not reserve or persist a turn"
    );
    assert!(
        messages.lock().expect("messages")[1].contains(&ModelMessage::UserInput(retained)),
        "an image inside the history budget must reach the follow-up request"
    );

    Ok(())
}

#[tokio::test]
async fn registered_models_reject_image_input_without_capability() -> Result<(), Box<dyn Error>> {
    // Arrange
    let registry = |image_input: bool| {
        let mut registry = ModelRegistry::new();
        registry
            .register(
                ExecutionIdentity::new("echo", "1").expect("identity"),
                ImageEchoModel {
                    calls: Arc::default(),
                    messages: Arc::default(),
                },
                ModelCapabilities::new(unbounded_model_profile()).with_image_input(image_input),
            )
            .expect("register");

        registry
    };
    let store = MemoryStore::new();
    let text_registry = registry(false);
    let harness = Harness::from_registry(&text_registry, "echo")?.store(Arc::new(store.clone()));
    let mut session = harness
        .session("no-images", extraction_schema()?)
        .create()
        .await?;

    // Act
    let durable = session.send(external_image_input(b"payload")?).await;
    let ephemeral = harness
        .run_once(external_image_input(b"payload")?, extraction_schema()?)
        .await;

    // Assert
    assert!(matches!(
        durable,
        Err(SessionError::Turn(TurnError::Model(
            ModelError::UnsupportedImageInput { .. }
        )))
    ));
    assert!(matches!(
        ephemeral,
        Err(TurnError::Model(ModelError::UnsupportedImageInput { .. }))
    ));
    assert!(
        session.transcript(TurnRange::All).await?.is_empty(),
        "rejected image input must not reserve or persist a turn"
    );
    let vision_registry = registry(true);
    let capable = Harness::from_registry(&vision_registry, "echo")?;
    capable
        .run_once(external_image_input(b"payload")?, extraction_schema()?)
        .await?;

    Ok(())
}

#[tokio::test]
async fn models_without_image_opt_in_reject_image_input() -> Result<(), Box<dyn Error>> {
    // Arrange
    let store = MemoryStore::new();
    let harness =
        Harness::new(ExternalModel, unbounded_context_budget()).store(Arc::new(store.clone()));
    let mut session = harness
        .session("unregistered", extraction_schema()?)
        .create()
        .await?;
    let mut registry = ModelRegistry::new();
    registry.register(
        ExecutionIdentity::new("text", "1")?,
        ExternalModel,
        ModelCapabilities::new(unbounded_model_profile()).with_image_input(true),
    )?;
    let registered = Harness::from_registry(&registry, "text")?;

    // Act
    let durable = session.send(external_image_input(b"payload")?).await;
    let ephemeral = harness
        .run_once(external_image_input(b"payload")?, extraction_schema()?)
        .await;
    let declared = registered
        .run_once(external_image_input(b"payload")?, extraction_schema()?)
        .await;

    // Assert
    assert!(matches!(
        durable,
        Err(SessionError::Turn(TurnError::Model(
            ModelError::UnsupportedImageInput { .. }
        )))
    ));
    assert!(matches!(
        ephemeral,
        Err(TurnError::Model(ModelError::UnsupportedImageInput { .. }))
    ));
    assert!(
        matches!(
            declared,
            Err(TurnError::Model(ModelError::UnsupportedImageInput { .. }))
        ),
        "a registration declaration must not bypass the model's own input check"
    );
    assert!(
        session.transcript(TurnRange::All).await?.is_empty(),
        "rejected image input must not reserve or persist a turn"
    );
    session.send("text still works").await?;

    Ok(())
}

#[tokio::test]
async fn image_host_requests_conflict_on_changed_content() -> Result<(), Box<dyn Error>> {
    // Arrange
    let calls = Arc::new(Mutex::new(0));
    let harness = Harness::new(
        ImageEchoModel {
            calls: Arc::clone(&calls),
            messages: Arc::default(),
        },
        unbounded_context_budget(),
    )
    .store(Arc::new(MemoryStore::new()))
    .execution_identity(ExecutionIdentity::new("echo", "1").expect("identity"));
    let schema = extraction_schema()?;
    let options = || TurnOptions::from_output(schema.clone());
    let mut session = harness
        .session("host-images", schema.clone())
        .create()
        .await?;

    // Act
    let first = session
        .turn(external_image_input(b"one")?)
        .options(options())
        .host_id("job")
        .await?;
    let retried = session
        .turn(external_image_input(b"one")?)
        .options(options())
        .host_id("job")
        .await?;
    let changed = session
        .turn(external_image_input(b"two")?)
        .options(options())
        .host_id("job")
        .await;

    // Assert
    assert_eq!(retried.output(), first.output());
    assert!(matches!(changed, Err(SessionError::HostTurnConflict)));
    assert_eq!(
        *calls.lock().expect("calls"),
        1,
        "repeating an image host ID must never rerun the model"
    );

    Ok(())
}

#[tokio::test]
async fn durable_run_repeating_its_host_id_returns_the_recorded_outcome()
-> Result<(), Box<dyn Error>> {
    // Arrange
    let calls = Arc::new(Mutex::new(0));
    let model = || ImageEchoModel {
        calls: Arc::clone(&calls),
        messages: Arc::default(),
    };
    let harness = Harness::new(model(), unbounded_context_budget())
        .store(Arc::new(MemoryStore::new()))
        .execution_identity(ExecutionIdentity::new("echo", "1").expect("identity"));
    let session = harness
        .session("host-runs", extraction_schema()?)
        .create()
        .await?;
    let unidentified = Harness::new(model(), unbounded_context_budget())
        .store(Arc::new(MemoryStore::new()))
        .session("host-runs", extraction_schema()?)
        .create()
        .await?;

    // Act
    let first = session.run(RunRequest::new("one").host_id("job")).await;
    // A second caller, such as a restarted host, resumes the stored session.
    let (events, retried) = harness
        .resume("host-runs")
        .await?
        .run(RunRequest::new("one").host_id("job"))
        .into_parts();
    let retried = retried.outcome().await;
    let changed = session.run(RunRequest::new("two").host_id("job")).await;
    let next = session.run(RunRequest::new("two").host_id("next")).await;
    let stateless = harness
        .run(
            RunRequest::new("one")
                .host_id("job")
                .output(extraction_schema()?),
        )
        .await;
    let refused = unidentified
        .run(RunRequest::new("one").host_id("job"))
        .await;

    // Assert
    let first_output = first.result?;
    assert_eq!(first_output, RunOutput::Json(json!({"name": "one"})));
    assert_eq!(retried.result?, first_output);
    assert_eq!(retried.usage, first.usage);
    assert_eq!(
        retried.report.model_requests().len(),
        first.report.model_requests().len()
    );
    drop(events);
    assert!(matches!(
        changed
            .result
            .expect_err("a changed request must conflict")
            .get_ref()
            .downcast_ref::<SessionError>(),
        Some(SessionError::HostTurnConflict)
    ));
    assert_eq!(next.result?, RunOutput::Json(json!({"name": "two"})));
    assert_eq!(stateless.result?, first_output);
    assert_eq!(
        refused
            .result
            .expect_err("a host ID needs an execution identity")
            .kind(),
        ErrorKind::Config
    );
    assert_eq!(
        *calls.lock().expect("calls"),
        3,
        "only the first durable run of each host ID and the stateless run call the model"
    );

    Ok(())
}

/// Drives one `bash` call and records the tools advertised on each request.
struct BashDrivingModel {
    advertised: Arc<Mutex<Vec<Vec<ToolDefinition>>>>,
}

#[async_trait]
impl Model for BashDrivingModel {
    async fn complete(&self, request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        if let Ok(mut advertised) = self.advertised.lock() {
            advertised.push(request.tools().to_vec());
        }
        let response =
            if let Some(ModelMessage::ToolResult { content, .. }) = request.messages().last() {
                ModelResponse::Output(serde_json::from_str(content).map_err(ModelError::request)?)
            } else {
                ModelResponse::ToolCall(ToolCall::from_json(
                    "command".into(),
                    "bash",
                    &json!({"command": request.prompt()}).to_string(),
                    None,
                )?)
            };

        Ok(ModelCompletion::from_response(response))
    }
}

struct ScriptedExecutor {
    workspace: PathBuf,
}

impl BashExecutor for ScriptedExecutor {
    fn identity(&self) -> &'static str {
        "scripted-container"
    }

    fn enforcement(&self) -> Enforcement {
        Enforcement::FileSystem
    }

    fn cleanup_scope(&self) -> CommandCleanupScope {
        CommandCleanupScope::PidNamespace
    }

    fn bind(&self) -> Result<Box<dyn BashProcess>, ExecutionError> {
        Ok(Box::new(ScriptedProcess {
            step: 0,
            workspace: self.workspace.clone(),
        }))
    }
}

struct ScriptedProcess {
    step: usize,
    workspace: PathBuf,
}

#[async_trait]
impl BashProcess for ScriptedProcess {
    async fn prepare(
        &mut self,
        command: &ExecutionCommand,
        policy: &ExecutionPolicy,
    ) -> Result<(), ExecutionError> {
        assert_eq!(command.executable(), Path::new("/bin/container-bash"));
        assert_eq!(command.directory(), Path::new("."));
        assert_eq!(
            command.arguments().last().map(OsString::as_os_str),
            Some(OsString::from("printf scripted").as_os_str())
        );
        assert_eq!(policy.workspace(), self.workspace);
        assert!(policy.exposes_host_information());
        assert!(
            policy
                .git_metadata()
                .iter()
                .all(|root| { policy.requested_access(root) == ExecutionAccess::ReadOnly })
        );
        assert_eq!(
            policy.requested_access(command.executable()),
            ExecutionAccess::Denied
        );

        Ok(())
    }

    async fn start(&mut self) -> Result<(), ExecutionError> {
        Ok(())
    }

    async fn next_event(&mut self, buffer: &mut [u8]) -> Result<ProcessEvent, ExecutionError> {
        self.step += 1;

        Ok(match self.step {
            1 => {
                buffer[..8].copy_from_slice(b"scripted");

                ProcessEvent::Output(OutputStream::Stdout, 8)
            }
            2 => ProcessEvent::Eof(OutputStream::Stdout),
            3 => ProcessEvent::Eof(OutputStream::Stderr),
            4 => ProcessEvent::MainExit(MainExit::Code(0)),
            _ => ProcessEvent::Quiescent,
        })
    }

    async fn cleanup(&mut self) -> Result<(), ExecutionError> {
        Ok(())
    }
}

#[tokio::test]
async fn external_executor_runs_bash_through_the_public_contract() -> Result<(), Box<dyn Error>> {
    // Arrange
    let directory = tempfile::tempdir()?;
    let root = directory.path().canonicalize()?;
    let configuration = BashConfig::for_executor(
        Arc::new(ScriptedExecutor {
            workspace: root.clone(),
        }),
        "/bin/container-bash".into(),
        "scripted-runtime-1".into(),
        std::time::Duration::from_secs(5),
        256,
    )?
    .with_host_information();
    let options = TurnOptions::from_output(OutputSchema::new(json!({"type": "object"}))?)
        .with_tools(ToolSet::empty().with_bash())
        .with_bash(configuration);
    let advertised = Arc::new(Mutex::new(Vec::new()));
    let model = BashDrivingModel {
        advertised: Arc::clone(&advertised),
    };
    let harness = Harness::new(model, unbounded_context_budget())
        .repository(repository_fixture::repository_with_host_git(&root));

    // Act
    let outcome = harness.turn("printf scripted", options).await?;
    let result: CommandOutcome = serde_json::from_value(outcome.into_output())?;

    // Assert
    assert_eq!(result.stdout, "scripted");
    assert_eq!(result.exit.exit_code, Some(0));
    assert_eq!(result.exit.termination, CommandTermination::Completed);
    assert_eq!(
        result.cleanup_scope,
        CommandCleanupScope::PidNamespace,
        "the executor's declared scope is carried on the outcome"
    );
    assert!(!result.truncated);
    assert!(!result.cleanup_failed);
    let bash = vec![ToolDefinition::bash(Enforcement::FileSystem)];
    assert_eq!(
        *advertised.lock().expect("advertised tools"),
        [bash.clone(), bash],
        "the bash description states the executor's enforcement"
    );
    let _explicit: Arc<dyn BashExecutor> = Arc::new(UnsandboxedExecutor::without_isolation());

    Ok(())
}

/// Custom provider that always reports a rate limit with a retry delay.
struct RateLimitedModel;

#[async_trait]
impl Model for RateLimitedModel {
    async fn complete(&self, _request: ModelRequest) -> Result<ModelCompletion, ModelError> {
        Err(ModelError::provider(
            429,
            Some(std::time::Duration::from_secs(2)),
            io::Error::other("slow down"),
        ))
    }
}

#[tokio::test]
async fn session_and_turn_failures_classify_through_the_crate_root() -> Result<(), Box<dyn Error>> {
    // Arrange
    let harness =
        Harness::new(ExternalModel, unbounded_context_budget()).store(Arc::new(MemoryStore::new()));
    let rate_limited = Harness::new(RateLimitedModel, unbounded_context_budget());

    // Act
    let missing = match harness.resume("missing").await {
        Ok(_) => return Err("a missing session should not resume".into()),
        Err(error) => HarnessError::from(error),
    };
    let rate_limited = match rate_limited.run_once("extract", extraction_schema()?).await {
        Ok(_) => return Err("a rate-limited model should fail the turn".into()),
        Err(error) => RunError::from(error),
    };

    // Assert
    assert_eq!(missing.kind(), ErrorKind::NotFound);
    assert!(!missing.is_retryable());
    assert_eq!(
        missing.to_string(),
        "persistent session `missing` does not exist"
    );
    assert_eq!(rate_limited.kind(), ErrorKind::RateLimited);
    assert!(rate_limited.is_retryable());
    assert_eq!(
        rate_limited.retry_after(),
        Some(std::time::Duration::from_secs(2))
    );
    assert!(matches!(
        rate_limited.get_ref().downcast_ref::<TurnError>(),
        Some(TurnError::Model(error)) if error.http_status() == Some(429)
    ));

    Ok(())
}

#[test]
fn detailed_errors_report_their_kind_and_convert_through_the_crate_root() {
    // Arrange
    let turn = TurnError::Model(ModelError::provider(
        422,
        None,
        io::Error::other("unsupported parameter"),
    ));
    let definition =
        ToolDefinition::new("clock", "Read the clock.", json!({"type": "object"})).expect("tool");
    let duplicate_tool = ToolSet::builder()
        .handler(Arc::new(Clock(definition.clone())))
        .handler(Arc::new(Clock(definition)))
        .build();

    // Act
    let session = SessionError::from(turn);
    let duplicate_tool = duplicate_tool.map(|_| ()).map_err(HarnessError::from);
    let blank_metadata = ModelMetadata::new(" ", "model").map_err(HarnessError::from);

    // Assert
    assert_eq!(session.kind(), ErrorKind::InvalidRequest);
    assert!(!session.kind().is_retryable());
    assert_eq!(RunError::from(session).kind(), ErrorKind::InvalidRequest);
    assert_eq!(BashError::Unavailable.kind(), ErrorKind::Config);
    assert_eq!(
        duplicate_tool.map_err(|error| error.kind()),
        Err(ErrorKind::Config)
    );
    assert_eq!(
        blank_metadata.map(|_| ()).map_err(|error| error.kind()),
        Err(ErrorKind::Config)
    );
}

/// Compiles only while open provider specifications stay cloneable and
/// shareable across tasks.
#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
const _: fn() = || {
    fn assert_shareable<T: Clone + Send + Sync + 'static>() {}
    assert_shareable::<ProviderSpec>();
    assert_shareable::<Auth>();
};

#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn external_consumer_serves_a_model_from_an_open_provider_specification() {
    // Arrange
    let gateway = ProviderSpec::new(
        "gateway",
        WireProtocol::ChatCompletions,
        "https://gateway.example/v1",
    )
    .with_auth(Auth::Header {
        name: "api-key".to_string(),
        value: "key".to_string(),
    })
    .with_reasoning(ReasoningMapping::Thinking(
        ThinkingOptions::default().with_preserve_reasoning(true),
    ))
    .with_reasoning_text_replay(true)
    .with_reasoning_family(ReasoningFamily::Providers(vec!["gateway-eu".into()]))
    .for_model("served-model");
    let responses = ProviderSpec::new("responses", WireProtocol::Responses, "https://r.example/v1")
        .with_reasoning(ReasoningMapping::Effort(EffortNames::default()))
        .for_model("m");

    // Act
    let client = ModelClient::from_spec(gateway);
    let invalid = ModelClient::from_spec(responses.clone().with_header("Content-Type", "x"));
    let modelless = ModelClient::from_spec(ProviderSpec::new(
        "responses",
        WireProtocol::Responses,
        "https://r.example/v1",
    ));

    // Assert
    assert!(matches!(modelless, Err(ProviderSpecError::MissingModel)));
    assert_eq!(responses.model(), Some("m"));
    let client = client.expect("valid specification");
    assert_eq!(client.metadata().provider(), "gateway");
    assert_eq!(
        client.metadata().reasoning_family(),
        &ReasoningFamily::Providers(vec!["gateway-eu".into()])
    );
    assert!(Model::replays_reasoning_text(&client));
    assert!(matches!(invalid, Err(ProviderSpecError::Invalid { .. })));
}

#[cfg(feature = "providers-openai")]
#[test]
fn external_consumer_builds_openai_presets() {
    // Arrange
    let spec = ProviderSpec::openai(OpenAiConfig {
        api_key: "key".to_string(),
        base_url: "https://api.example/v1".to_string(),
        model: "gpt-6-luna".to_string(),
    });

    // Act
    let client = ModelClient::from_spec(spec.clone());

    // Assert
    assert_eq!(spec.model(), Some("gpt-6-luna"));
    assert_eq!(
        client.expect("valid preset").metadata().model(),
        "gpt-6-luna"
    );
}

#[cfg(feature = "providers-anthropic")]
#[test]
fn external_consumer_builds_claude_clients() {
    // Arrange
    let config = AnthropicConfig {
        api_key: "key".to_string(),
        base_url: DEFAULT_ANTHROPIC_BASE_URL.to_string(),
        model: CLAUDE_OPUS_5_5.to_string(),
    };

    // Act
    let client = ModelClient::anthropic(config).expect("valid configuration");

    // Assert
    assert_eq!(client.metadata().provider(), "anthropic");
    assert_eq!(client.metadata().model(), "claude-opus-5-5");
    assert_eq!(
        Model::profile(&client).map(ModelProfile::context_window_tokens),
        Some(1_000_000)
    );
}

#[cfg(feature = "providers-compat")]
#[test]
fn external_consumer_builds_compatible_presets() {
    // Arrange
    let spec = ProviderSpec::openai_compatible(OpenAiCompatibleConfig {
        api_key: None,
        base_url: "http://127.0.0.1:11434/v1".to_string(),
        model: "llama3.3".to_string(),
    });

    // Act
    let client = ModelClient::from_spec(spec);

    // Assert
    assert_eq!(
        client.expect("valid preset").metadata().provider(),
        "openai_compatible"
    );
}
