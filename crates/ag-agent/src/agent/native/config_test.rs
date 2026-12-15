//! Native harness configuration unit tests covering model listing, provider
//! registration, sign-in, environments, and session storage.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ag_contracts::{
    CommandScope, HostCacheSharing, PermissionMode, ReasoningLevel, SessionCommandRequest,
    ToolEnvironment, TurnNotice,
};
use ag_harness::bash::BashConfig;
use ag_harness::catalog::{ModelId, ModelSpec};
use ag_harness::lifecycle::LifecycleEvent;
use ag_harness::model::{
    ModelCapabilities, ModelClient, ModelMetadata, ModelProfile, ModelRegistry, ModelRequest,
    ReasoningEffort,
};
use ag_harness::provider::{
    AnthropicConfig, CostTier, DEEPSEEK_FLASH, DEEPSEEK_V4_PRO, GEMINI_4_CARBON, GEMINI_4_NEON,
    GLM_5_3, GLM_5_3_FLASH, HY4_FLASH, MINIMAX_M3_1_FLASH, ModelConfiguration, ModelProvider,
    RunningModel,
};
use ag_harness::recovery::ExecutionIdentity;
use ag_harness::store::{MemoryStore, SessionStore, SqliteStore};
use ag_harness::{
    Delegation, Harness, HarnessBuildError, Model, OutputSchema, StructuredOutputMode,
};
use ag_protocol::{ProtocolRequestProfile, SessionTurnKind};
use ag_session::{
    AgentModel, ConfiguredContextWindow, HarnessModelOption, HarnessModelStatus, ModelCost,
    ServedModel,
};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::{
    FALLBACK_MODEL_PROFILE, HarnessContext, ModelSelection, NativeHarnessConfig, ResumeOnlyModel,
    RunOptions, bash_environment, chatgpt_auth_file, configuration_status, harness_models,
    model_cost, output_schema, provider_display_name, reasoning_effort, repository, running_model,
    system_prompt, unicode_environment,
};
use crate::agent::model_profile;
use crate::agent::native::sandbox::{CommandSandbox, SESSION_SANDBOX, UTILITY_SANDBOX};

/// Returns the output schema of an ordinary chat session turn.
fn session_schema() -> OutputSchema {
    output_schema(
        ProtocolRequestProfile::SessionTurn,
        Some(SessionTurnKind::Chat),
    )
    .expect("schema")
}

#[test]
fn the_system_prompt_reads_exactly_as_before_it_became_a_template() {
    // Arrange
    let expected = concat!(
        "You are a coding agent working inside one Git worktree through tools. Use only the tools ",
        "offered on the current turn: `read` inspects files, `write` applies unified-diff \
         patches, ",
        "and `bash` runs shell commands in the worktree. Call a tool immediately when you need \
         it; ",
        "never narrate, promise, or defer a tool call. Claim a change or command result only \
         after ",
        "the tool reports it."
    );

    // Act
    let prompt = system_prompt();

    // Assert
    assert_eq!(prompt, expected);
}

#[test]
/// Asks for the base URL of a keyed provider without a default endpoint,
/// such as Qwen, while Kimi's default endpoint needs none.
fn configuration_status_requires_a_base_url_only_without_a_default() {
    // Arrange
    let environment = environment(&[("DASHSCOPE_API_KEY", "key"), ("KIMI_API_KEY", "key")]);

    // Act
    let qwen = configuration_status(ModelProvider::Qwen, &environment, |_| false);
    let kimi = configuration_status(ModelProvider::Kimi, &environment, |_| false);

    // Assert
    assert_eq!(
        qwen,
        HarnessModelStatus::MissingConfiguration("DASHSCOPE_BASE_URL")
    );
    assert_eq!(kimi, HarnessModelStatus::Ready);
}

#[test]
/// Asks for a missing base URL before a missing key, so that saving a key
/// never marks ready a provider that still cannot serve requests.
fn configuration_status_asks_for_the_base_url_before_the_key() {
    // Arrange
    let without_url = environment(&[]);
    let with_url = environment(&[("DASHSCOPE_BASE_URL", "https://dashscope.test/v1")]);

    // Act
    let missing_both = configuration_status(ModelProvider::Qwen, &without_url, |_| false);
    let missing_key = configuration_status(ModelProvider::Qwen, &with_url, |_| false);

    // Assert
    assert_eq!(
        missing_both,
        HarnessModelStatus::MissingConfiguration("DASHSCOPE_BASE_URL")
    );
    assert_eq!(missing_key, HarnessModelStatus::ApiKeyRequired("qwen"));
}

#[test]
/// Locates Agentty's `ChatGPT` sign-in from the named file, then its data
/// directory, then the home directory.
fn chatgpt_auth_file_prefers_the_named_file_then_agentty_root_then_home() {
    // Arrange
    let named = environment(&[
        ("CHATGPT_AUTH_FILE", "/tmp/sign-in.json"),
        ("AGENTTY_ROOT", "/data/agentty"),
    ]);
    let root = environment(&[
        ("CHATGPT_AUTH_FILE", " "),
        ("AGENTTY_ROOT", "/data/agentty"),
    ]);
    // A data directory is used as given, as `agentty`'s `home.rs` reads it.
    let spaced_root = environment(&[("AGENTTY_ROOT", "/data ")]);
    let home = environment(&[("AGENTTY_ROOT", ""), ("HOME", "/home/user")]);

    // Act
    let locations = [
        chatgpt_auth_file(&named),
        chatgpt_auth_file(&root),
        chatgpt_auth_file(&spaced_root),
        chatgpt_auth_file(&home),
        chatgpt_auth_file(&BTreeMap::new()),
    ];

    // Assert
    assert_eq!(
        locations,
        [
            Some(PathBuf::from("/tmp/sign-in.json")),
            Some(PathBuf::from("/data/agentty/auth/chatgpt.json")),
            Some(PathBuf::from("/data /auth/chatgpt.json")),
            Some(PathBuf::from("/home/user/.agentty/auth/chatgpt.json")),
            None,
        ]
    );
}

#[test]
/// Registers a `ChatGPT` model from the sign-in under `AGENTTY_ROOT` alone,
/// since the harness keeps no default credential location.
fn chatgpt_registry_reads_the_sign_in_under_agentty_root() {
    // Arrange
    let (directory, auth_file) = signed_in_auth_file();
    let root = tempfile::tempdir().expect("data root");
    std::fs::create_dir_all(root.path().join("auth")).expect("auth directory");
    std::fs::copy(&auth_file, root.path().join("auth/chatgpt.json")).expect("sign-in");
    drop(directory);
    let root_value = root.path().to_str().expect("UTF-8 path");
    let environment = environment(&[("AGENTTY_ROOT", root_value)]);
    let selection =
        ModelSelection::resolve("chatgpt/gpt-6.1-sol", &environment).expect("served model");

    // Act
    let registry = selection.registry(&environment, None);

    // Assert
    let registry = registry.expect("registry");
    let registration = registry.resolve(&selection.key()).expect("registration");
    assert_eq!(registration.identity().revision(), "agentty-native-2");
}

#[test]
/// Summarizes on the requested model only when it is another harness model
/// that is ready now and declares structured output; every other request
/// falls back to the session's model.
fn summary_model_falls_back_to_the_session_model() {
    // Arrange
    let environment = environment(&[
        ("DASHSCOPE_API_KEY", "key"),
        ("DASHSCOPE_BASE_URL", "http://qwen"),
        ("MODEL_API_KEY", "key"),
        ("OPENAI_API_KEY", "sk-key"),
        ("CHATGPT_AUTH_FILE", "/tmp/chatgpt.json"),
    ]);
    let session = ModelSelection::resolve("muse-spark-1.3", &environment).expect("session");
    let cases: [(Option<&str>, bool, Option<&str>); 10] = [
        // Unset: the session model compacts.
        (None, true, None),
        // A ready model with structured output compacts.
        (Some("gpt-6.1-sol"), false, Some("openai/gpt-6.1-sol")),
        // Credentials missing.
        (Some("claude-haiku-5-5"), true, None),
        // Ready, but without structured output.
        (Some("qwen3.8-flash"), true, None),
        // A local server's model declares no structured output.
        (Some("openai-compatible/qwen3:latest"), true, None),
        // The session's own model.
        (Some("muse-spark-1.3"), true, None),
        // A model no harness provider serves, such as an agent CLI's.
        (Some("gemini-4-argon"), true, None),
        (Some(""), true, None),
        // A sign-in provider compacts only while signed in.
        (Some("chatgpt/gpt-6-luna"), false, None),
        (Some("chatgpt/gpt-6-luna"), true, Some("chatgpt/gpt-6-luna")),
    ];

    for (requested, signed_in, expected) in cases {
        // Act
        let summary = session.summary_model(requested, &environment, |_| signed_in);

        // Assert
        assert_eq!(
            summary.as_ref().map(ModelSelection::key).as_deref(),
            expected,
            "{requested:?}"
        );
    }
}

#[test]
/// Names a model as users pick it: `ChatGPT` plan and local server models
/// with their provider, other cataloged models bare, and unknown keys as
/// given.
fn model_ids_keep_the_provider_users_pick_them_by() {
    // Arrange
    let keys = [
        "chatgpt/gpt-6-luna",
        "openai/gpt-6-luna",
        "openai-compatible/qwen3:latest",
        "muse/muse-spark-1.3",
        "host/unknown",
    ];

    // Act
    let ids = keys.map(ModelSelection::model_id_of);

    // Assert
    assert_eq!(
        ids,
        [
            "chatgpt/gpt-6-luna",
            "gpt-6-luna",
            "openai-compatible/qwen3:latest",
            "muse-spark-1.3",
            "host/unknown",
        ]
    );
}

#[test]
/// Builds a harness that summarizes on a usable summary model, and one that
/// summarizes on its own model when the summary model's client cannot be
/// built or a session refuses it, without failing either.
fn harness_summarizes_on_a_usable_summary_model() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree");
    let real_path = std::env::var("PATH").expect("test PATH should be set");
    let keyed = environment(&[
        ("MODEL_API_KEY", "key"),
        ("OPENAI_API_KEY", "sk-key"),
        ("PATH", &real_path),
    ]);
    let unkeyed_summary = environment(&[("MODEL_API_KEY", "key"), ("PATH", &real_path)]);
    let repository = repository(worktree.path(), &keyed).expect("repository");
    let session = ModelSelection::resolve("muse-spark-1.3", &keyed).expect("session");
    let summary = ModelSelection::resolve("gpt-6.1-sol", &keyed).expect("summary");
    let context = |environment| HarnessContext {
        approval: None,
        compacts: true,
        delegate_model: None,
        environment,
        instruction_files: true,
        reasoning_level: ReasoningLevel::Medium,
        repository: &repository,
        running_model: None,
        sandbox: SESSION_SANDBOX,
        summary_model: Some(&summary),
    };

    // Act
    let summarizing = session.harness(&context(&keyed), |_: LifecycleEvent| {});
    let unsummarized = session.harness(&context(&unkeyed_summary), |_: LifecycleEvent| {});
    let mut refused = false;
    context(&keyed).apply_summary_model(|_| {
        refused = true;

        Err(HarnessBuildError::ModelRequired.into())
    });
    let unlisted = ModelSelection::resolve("openai-compatible/local", &keyed)
        .expect("served model")
        .catalog_entry(&keyed);

    // Assert
    let summarizing = summarizing.expect("harness with a summary model");
    let unsummarized = unsummarized.expect("harness without a summary model");
    assert_eq!(
        summarizing.summary_model().map(ModelId::as_str),
        Some("openai/gpt-6.1-sol")
    );
    assert_eq!(unsummarized.summary_model(), None);
    assert!(refused);
    let key = |harness: &Harness| {
        harness
            .model_registration()
            .map(|registration| registration.identity().key().to_string())
    };
    // The summary model never changes the recorded registration.
    assert_eq!(key(&summarizing).as_deref(), Some("muse/muse-spark-1.3"));
    assert_eq!(key(&unsummarized), key(&summarizing));
    assert!(
        unlisted
            .err()
            .is_some_and(|error| error.contains("does not list")),
    );
}

#[test]
/// Delegates only to another cataloged model of the session's own provider,
/// and says which model was refused and why.
fn delegate_model_is_a_cataloged_model_of_the_session_provider() {
    // Arrange
    let environment = environment(&[]);
    let session = ModelSelection::resolve("claude-sonnet-5-5", &environment).expect("session");
    let local = ModelSelection::resolve("openai-compatible/big", &environment).expect("local");
    let accepted = [
        ("claude-haiku-5-5", Some("anthropic/claude-haiku-5-5")),
        // The session's own model names nothing.
        ("claude-sonnet-5-5", None),
    ];
    let refused = [
        (
            &session,
            "gpt-6-luna",
            "Cannot delegate to model `gpt-6-luna`: provider `openai` serves it, and delegated \
             questions stay with the session model's provider `anthropic`.",
        ),
        (
            &session,
            "gemini-4-argon",
            "Cannot delegate to model `gemini-4-argon`: The harness does not serve model \
             `gemini-4-argon`.",
        ),
        (
            &local,
            "openai-compatible/small",
            "Cannot delegate to model `openai-compatible/small`: the harness provider catalog \
             does not list it.",
        ),
    ];

    for (requested, expected) in accepted {
        // Act
        let delegate = session.delegate_model(requested, &environment);

        // Assert
        assert_eq!(
            delegate.map(|delegate| delegate.as_ref().map(ModelSelection::key)),
            Ok(expected.map(str::to_string)),
            "{requested}"
        );
    }
    for (session, requested, expected) in refused {
        // Act
        let delegate = session.delegate_model(requested, &environment);

        // Assert
        assert_eq!(delegate, Err(expected.to_string()));
    }
}

#[test]
/// Builds a harness whose delegated questions go to the named model, and
/// fails, naming that model, when its client cannot be built or the harness
/// refuses it.
fn harness_delegates_to_the_named_model_or_fails() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree");
    let real_path = std::env::var("PATH").expect("test PATH should be set");
    let keyed = environment(&[("ANTHROPIC_API_KEY", "key"), ("PATH", &real_path)]);
    let unkeyed = environment(&[("PATH", &real_path)]);
    let repository = repository(worktree.path(), &keyed).expect("repository");
    let session = ModelSelection::resolve("claude-sonnet-5-5", &keyed).expect("session");
    let delegate = session
        .delegate_model("claude-haiku-5-5", &keyed)
        .expect("delegate model");
    let context = |environment, delegate_model| HarnessContext {
        approval: None,
        compacts: false,
        delegate_model,
        environment,
        instruction_files: true,
        reasoning_level: ReasoningLevel::Medium,
        repository: &repository,
        running_model: None,
        sandbox: SESSION_SANDBOX,
        summary_model: None,
    };

    // Act
    let delegating = session.harness(&context(&keyed, delegate.as_ref()), |_: LifecycleEvent| {});
    let plain = session.harness(&context(&keyed, None), |_: LifecycleEvent| {});
    let unkeyed_delegate = context(&unkeyed, delegate.as_ref()).apply_delegate_model(|_| Ok(()));
    let refused = context(&keyed, delegate.as_ref())
        .apply_delegate_model(|_| Err(HarnessBuildError::ModelRequired.into()));

    // Assert
    let delegating = delegating.expect("harness with a delegate model");
    let plain = plain.expect("harness without a delegate model");
    assert_eq!(
        delegating.delegate_model().map(ModelId::as_str),
        Some("anthropic/claude-haiku-5-5")
    );
    assert_eq!(plain.delegate_model(), None);
    for error in [unkeyed_delegate, refused] {
        let error = error.expect_err("the delegate model should be refused");
        assert!(
            error.starts_with("Cannot delegate to model `claude-haiku-5-5`: "),
            "{error}"
        );
    }
}

#[test]
/// Offers the `delegate` tool only when a turn turns delegation on, with the
/// harness's default bounds.
fn run_options_delegate_only_when_asked() {
    // Arrange
    let options = || RunOptions::without_tools(session_schema());

    // Act
    let default = options();
    let off = options().with_delegation(false);
    let on = options().with_delegation(true);

    // Assert
    assert_eq!(default.delegation, None);
    assert_eq!(off.delegation, None);
    assert_eq!(on.delegation, Some(Delegation::new()));
}

/// Builds an environment snapshot from string pairs.
fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect()
}

/// Returns the served model `name`.
fn served(name: &str) -> AgentModel {
    AgentModel::OpenAiCompatible(ServedModel::new(name).expect("served name"))
}

/// Returns a base URL on a port nothing listens on.
fn unreachable_base_url() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("free port");
    let address = listener.local_addr().expect("address");

    format!("http://{address}/v1")
}

/// Writes a stored `ChatGPT` sign-in and returns its directory and file path.
fn signed_in_auth_file() -> (tempfile::TempDir, String) {
    let directory = tempfile::tempdir().expect("auth directory");
    let auth_file = directory.path().join("chatgpt.json");
    let credentials = json!({
        "access_token": "access",
        "client_id": "client",
        "email": null,
        "expires_at": u64::MAX,
        "ext_agent_host_id": "host",
        "id_token": "id",
        "refresh_token": "refresh",
        "scopes": []
    });
    std::fs::write(&auth_file, credentials.to_string()).expect("credential file");
    let auth_file = auth_file.to_str().expect("UTF-8 path").to_string();

    (directory, auth_file)
}

/// Mounts Ollama's `/api/ps` reporting `qwen3:latest` loaded with `window`.
async fn mount_loaded_window(server: &MockServer, window: u64) {
    Mock::given(method("GET"))
        .and(path("/api/ps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "models": [{"name": "qwen3:latest", "context_length": window}]
        })))
        .mount(server)
        .await;
}

#[tokio::test]
/// Lists the configured local model first, then every paid catalog model with
/// the variable its provider still needs.
async fn harness_models_list_local_then_paid_models_with_their_status() {
    // Arrange, Act
    let options = harness_models_with_muse_and_kimi_keys().await;

    // Assert
    let summary = options
        .iter()
        .map(|option| (option.model, option.cost, option.status))
        .collect::<Vec<_>>();
    let anthropic = HarnessModelStatus::ApiKeyRequired("anthropic");
    let dashscope = HarnessModelStatus::MissingConfiguration("DASHSCOPE_BASE_URL");
    let deepseek = HarnessModelStatus::ApiKeyRequired("deepseek");
    let gemini = HarnessModelStatus::ApiKeyRequired("gemini");
    let minimax = HarnessModelStatus::ApiKeyRequired("minimax");
    let openai = HarnessModelStatus::ApiKeyRequired("openai");
    let ready = HarnessModelStatus::Ready;
    let sign_in = HarnessModelStatus::SignInRequired("ag-harness login chatgpt");
    let tencent = HarnessModelStatus::ApiKeyRequired("tencent");
    let zai = HarnessModelStatus::ApiKeyRequired("zai");
    assert_eq!(
        summary,
        vec![
            (served("qwen3:latest"), ModelCost::Local, ready),
            (AgentModel::MuseSpark13, ModelCost::Standard, ready),
            (AgentModel::MuseSpark13Contributor, ModelCost::Cheap, ready),
            // Kimi defaults to Moonshot AI's international endpoint.
            (AgentModel::KimiK3, ModelCost::Premium, ready),
            (AgentModel::Qwen38Max, ModelCost::Standard, dashscope),
            (AgentModel::QwenPlus, ModelCost::Cheap, dashscope),
            (AgentModel::Qwen38Flash, ModelCost::Cheap, dashscope),
            (AgentModel::Qwen37Flash, ModelCost::Cheap, dashscope),
            (AgentModel::ChatGptGpt61Sol, ModelCost::Plan, sign_in),
            (AgentModel::ChatGptGpt61Terra, ModelCost::Plan, sign_in),
            (AgentModel::ChatGptGpt62Sol, ModelCost::Plan, sign_in),
            (AgentModel::ChatGptGpt62Astra, ModelCost::Plan, sign_in),
            (AgentModel::ChatGptGpt6Astra, ModelCost::Plan, sign_in),
            (AgentModel::ChatGptGpt6Sol, ModelCost::Plan, sign_in),
            (AgentModel::ChatGptGpt6Luna, ModelCost::Plan, sign_in),
            (AgentModel::Gpt61Sol, ModelCost::Standard, openai),
            (AgentModel::Gpt62Sol, ModelCost::Standard, openai),
            (AgentModel::Gpt62Astra, ModelCost::Premium, openai),
            (AgentModel::Gpt6Astra, ModelCost::Premium, openai),
            (AgentModel::Gpt6Luna, ModelCost::Cheap, openai),
            (AgentModel::ClaudeSonnet55, ModelCost::Standard, anthropic),
            (AgentModel::ClaudeOpus55, ModelCost::Premium, anthropic),
            (AgentModel::ClaudeFable52, ModelCost::Premium, anthropic),
            (AgentModel::ClaudeHaiku55, ModelCost::Cheap, anthropic),
            (AgentModel::DeepSeekV4Pro, ModelCost::Standard, deepseek),
            (AgentModel::DeepSeekFlash, ModelCost::Cheap, deepseek),
            (AgentModel::Glm53, ModelCost::Standard, zai),
            (AgentModel::Glm53Flash, ModelCost::Cheap, zai),
            (AgentModel::MiniMaxM31Flash, ModelCost::Cheap, minimax),
            (AgentModel::Hy4Flash, ModelCost::Cheap, tencent),
            (AgentModel::Gemini4Neon, ModelCost::Premium, gemini),
            (AgentModel::Gemini4Carbon, ModelCost::Premium, gemini),
        ]
    );
}

#[tokio::test]
/// Names each listed model's provider and shows the context window the
/// harness catalog or Agentty declares for it.
async fn harness_models_name_their_providers_and_windows() {
    // Arrange, Act
    let options = harness_models_with_muse_and_kimi_keys().await;

    // Assert
    assert_eq!(options[0].provider, "OpenAI-compatible server");
    // The harness catalog declares the DeepSeek, GLM, MiniMax, Tencent, and
    // Gemini windows.
    for (index, provider, window) in [
        (24, "DeepSeek", 1_048_576),
        (25, "DeepSeek", 1_048_576),
        (26, "Z.ai", 1_000_000),
        (27, "Z.ai", 1_000_000),
        (28, "MiniMax", 1_000_000),
        (29, "Tencent TokenHub", 1_048_576),
        (30, "Google AI Studio", 1_048_576),
        (31, "Google AI Studio", 1_048_576),
    ] {
        assert_eq!(options[index].provider, provider, "{index}");
        assert_eq!(options[index].context_window, Some(window), "{index}");
    }
    assert_eq!(options[1].provider, "Muse");
    assert_eq!(options[3].provider, "Kimi");
    assert_eq!(options[4].provider, "Qwen");
    assert_eq!(options[8].provider, "ChatGPT plan");
    assert_eq!(options[15].provider, "OpenAI");
    assert_eq!(options[16].provider, "OpenAI");
    assert_eq!(options[17].provider, "OpenAI");
    let sonnet = options
        .iter()
        .find(|option| option.model == AgentModel::ClaudeSonnet55)
        .expect("Claude Sonnet is listed");
    assert_eq!(sonnet.provider, "Anthropic");
    // Only Muse's contributor tier lets the provider train on prompts.
    assert_eq!(
        options
            .iter()
            .filter(|option| option.trains_on_prompts)
            .map(|option| option.model)
            .collect::<Vec<_>>(),
        [AgentModel::MuseSpark13Contributor]
    );
    // The harness catalog declares the ChatGPT-plan windows.
    assert_eq!(options[8].context_window, Some(500_000));
    assert_eq!(options[10].context_window, Some(500_000));
    assert_eq!(options[11].context_window, Some(272_000));
    // The harness catalog declares the Qwen flash window, and Agentty its
    // fitted Qwen3.8-Max and Qwen-Plus profiles.
    assert_eq!(options[6].context_window, Some(1_000_000));
    assert_eq!(options[4].context_window, Some(1_000_000));
    assert_eq!(options[5].context_window, Some(1_000_000));
    // The harness catalog declares the Muse and Kimi windows.
    assert_eq!(options[1].context_window, Some(1_048_576));
    assert_eq!(options[3].context_window, Some(1_048_576));
    // Shared Codex models show the window the harness runs them with.
    for (index, model) in [
        (15, "gpt-6.1-sol"),
        (16, "gpt-6.2-sol"),
        (17, "gpt-6.2-astra"),
    ] {
        assert_eq!(
            options[index].context_window,
            ModelProvider::OpenAi
                .declared_profile(model, |_| Err(std::env::VarError::NotPresent))
                .expect("OpenAI profiles read no environment")
                .map(ModelProfile::context_window_tokens),
            "{model}"
        );
    }
}

/// Lists the harness models with Muse and Kimi keys, no reachable local
/// server, and ` qwen3:latest ` as the configured local model.
async fn harness_models_with_muse_and_kimi_keys() -> Vec<HarnessModelOption> {
    let environment = environment(&[
        ("KIMI_API_KEY", "key"),
        ("MODEL_API_KEY", "key"),
        ("OPENAI_COMPATIBLE_BASE_URL", &unreachable_base_url()),
        ("OPENAI_COMPATIBLE_MODEL", " qwen3:latest "),
    ]);

    harness_models(&environment, |_| false).await
}

#[tokio::test]
/// Marks ChatGPT-plan models ready once the credential file the environment
/// locates exists, and asks for sign-in otherwise.
async fn harness_models_report_the_chatgpt_sign_in() {
    // Arrange
    let environment = environment(&[
        ("CHATGPT_AUTH_FILE", "/credentials/chatgpt.json"),
        ("OPENAI_COMPATIBLE_BASE_URL", &unreachable_base_url()),
    ]);
    let plan_statuses = |options: Vec<HarnessModelOption>| {
        options
            .into_iter()
            .filter(|option| option.cost == ModelCost::Plan)
            .map(|option| option.status)
            .collect::<Vec<_>>()
    };

    // Act
    let signed_in = harness_models(&environment, |path| {
        path == Path::new("/credentials/chatgpt.json")
    })
    .await;
    let signed_out = harness_models(&environment, |_| false).await;

    // Assert
    assert_eq!(plan_statuses(signed_in), [HarnessModelStatus::Ready; 7]);
    assert_eq!(
        plan_statuses(signed_out),
        [HarnessModelStatus::SignInRequired("ag-harness login chatgpt"); 7]
    );
}

#[test]
/// Names every provider the way users know it.
fn providers_have_display_names() {
    // Arrange, Act, Assert
    assert_eq!(
        ModelProvider::all()
            .iter()
            .map(|provider| provider_display_name(*provider))
            .collect::<Vec<_>>(),
        [
            "Muse",
            "Kimi",
            "Qwen",
            "DeepSeek",
            "Z.ai",
            "MiniMax",
            "Tencent TokenHub",
            "Google AI Studio",
            "OpenAI",
            "ChatGPT plan",
            "Anthropic",
            "OpenAI-compatible server"
        ]
    );
}

#[test]
/// Shows every catalog price class as the matching model cost.
fn catalog_cost_tiers_map_to_model_costs() {
    // Arrange
    let tiers = [
        CostTier::Local,
        CostTier::Plan,
        CostTier::Cheap,
        CostTier::Standard,
        CostTier::Premium,
    ];

    // Act
    let costs = tiers.map(model_cost);

    // Assert
    assert_eq!(
        costs,
        [
            ModelCost::Local,
            ModelCost::Plan,
            ModelCost::Cheap,
            ModelCost::Standard,
            ModelCost::Premium
        ]
    );
}

#[tokio::test]
/// Lists every model a reachable Ollama serves once, marking models without
/// tool calls, and keeps its reported windows.
async fn harness_models_list_discovered_ollama_models() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": [
            {
                "name": "qwen3:latest",
                "details": {"context_length": 40960},
                "capabilities": ["completion", "tools"]
            },
            {
                "name": "gemma:latest",
                "details": {"context_length": 8192},
                "capabilities": ["completion"]
            }
        ]})))
        .mount(&server)
        .await;
    mount_loaded_window(&server, 4096).await;
    let environment = environment(&[
        (
            "OPENAI_COMPATIBLE_BASE_URL",
            &format!("{}/v1", server.uri()),
        ),
        ("OPENAI_COMPATIBLE_MODEL", "qwen3:latest"),
    ]);

    // Act
    let options = harness_models(&environment, |_| false).await;

    // Assert
    let local = options
        .iter()
        .filter(|option| !option.cost.is_paid())
        .collect::<Vec<_>>();
    assert_eq!(local.len(), 2);
    assert_eq!(local[0].model, served("qwen3:latest"));
    assert_eq!(local[0].provider, "Ollama");
    assert_eq!(local[0].status, HarnessModelStatus::Ready);
    assert_eq!(local[0].context_window, Some(40_960));
    assert_eq!(local[0].loaded_context_window, Some(4096));
    assert_eq!(local[0].configured_context_window, None);
    assert_eq!(local[1].model, served("gemma:latest"));
    assert_eq!(local[1].status, HarnessModelStatus::NoToolSupport);
}

#[tokio::test]
/// Sizes a local turn to the window the server runs and refuses a window
/// that would silently drop conversation history.
async fn running_model_checks_the_local_server() {
    // Arrange
    let roomy = MockServer::start().await;
    mount_loaded_window(&roomy, 32_768).await;
    let cramped = MockServer::start().await;
    mount_loaded_window(&cramped, 4096).await;
    let base_url = |server: &MockServer| {
        environment(&[(
            "OPENAI_COMPATIBLE_BASE_URL",
            &format!("{}/v1", server.uri()),
        )])
    };
    let local = ModelSelection::resolve("openai-compatible/qwen3:latest", &environment(&[]))
        .expect("served model");
    let hosted = ModelSelection::resolve("kimi-k3", &environment(&[])).expect("kimi-k3");
    let unreachable = environment(&[("OPENAI_COMPATIBLE_BASE_URL", &unreachable_base_url())]);

    // Act
    let roomy_window = running_model(&local, &base_url(&roomy)).await;
    let cramped_window = running_model(&local, &base_url(&cramped)).await;
    let hosted_window = running_model(&hosted, &environment(&[])).await;
    let unreachable_window = running_model(&local, &unreachable).await;

    // Assert
    assert_eq!(
        roomy_window,
        Ok(Some(RunningModel::loaded_by_ollama(32_768)))
    );
    let error = cramped_window.expect_err("a 4,096-token window is too small");
    assert!(error.contains("4096-token context window"), "{error}");
    assert!(error.contains("OLLAMA_CONTEXT_LENGTH=32768"), "{error}");
    assert_eq!(hosted_window, Ok(None));
    assert_eq!(unreachable_window, Ok(None));
}

/// Returns an environment naming `server` as the local endpoint, with
/// `variables` beside it.
fn local_endpoint(server: &MockServer, variables: &[(&str, &str)]) -> BTreeMap<String, String> {
    let mut environment = environment(variables);
    environment.insert("OPENAI_COMPATIBLE_BASE_URL".to_string(), server.uri());

    environment
}

/// Mounts a models API on `server` answering `body`.
async fn mount_models(server: &MockServer, body: ResponseTemplate) {
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(body)
        .mount(server)
        .await;
}

#[tokio::test]
/// Sizes a turn to the window and response limit a server's models API
/// lists, and keeps the default when the listing says nothing usable.
async fn running_model_reads_the_window_a_models_api_lists() {
    // Arrange
    let listing = MockServer::start().await;
    mount_models(
        &listing,
        ResponseTemplate::new(200).set_body_json(json!({"data": [
            {
                "id": "vendor/large",
                "context_length": 1_048_576,
                "top_provider": {"context_length": 1_048_576, "max_completion_tokens": 4096}
            },
            {"id": "vendor/unreported"}
        ]})),
    )
    .await;
    let not_json = MockServer::start().await;
    mount_models(
        &not_json,
        ResponseTemplate::new(200).set_body_string("<html>Sign in</html>"),
    )
    .await;
    let selection = |model: &str| {
        ModelSelection::resolve(&format!("openai-compatible/{model}"), &environment(&[]))
            .expect("served model")
    };
    let large = selection("vendor/large");
    let listed_environment = local_endpoint(&listing, &[]);

    // Act
    let listed = running_model(&large, &listed_environment).await;
    let unreported = running_model(&selection("vendor/unreported"), &listed_environment).await;
    let missing = running_model(&selection("vendor/missing"), &listed_environment).await;
    let undecoded = running_model(&large, &local_endpoint(&not_json, &[])).await;

    // Assert
    let listed = listed.expect("a roomy window passes");
    assert_eq!(listed, Some(RunningModel::listed(1_048_576, Some(4096))));
    assert_eq!(
        large.context_window(&listed_environment, listed),
        Some(1_048_576)
    );
    assert_eq!(unreported, Ok(None));
    assert_eq!(missing, Ok(None));
    assert_eq!(undecoded, Ok(None));
    assert_eq!(
        large.context_window(&listed_environment, None),
        Some(32_768)
    );
}

#[tokio::test]
/// Refuses a listed window too small for harness turns unless the user
/// declared the window, which a listing never lowers.
async fn running_model_refuses_a_small_listed_window_unless_one_is_declared() {
    // Arrange
    let server = MockServer::start().await;
    mount_models(
        &server,
        ResponseTemplate::new(200)
            .set_body_json(json!({"data": [{"id": "small", "context_length": 8192}]})),
    )
    .await;
    let small = ModelSelection::resolve("openai-compatible/small", &environment(&[]))
        .expect("served model");
    let declared_environment =
        local_endpoint(&server, &[("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "65536")]);

    // Act
    let undeclared = running_model(&small, &local_endpoint(&server, &[])).await;
    let declared = running_model(&small, &declared_environment).await;

    // Assert
    let error = undeclared.expect_err("an 8,192-token window is too small");
    assert!(error.contains("lists `small` with a 8192-token"), "{error}");
    assert!(
        error.contains("OPENAI_COMPATIBLE_CONTEXT_WINDOW"),
        "{error}"
    );
    assert!(!error.contains("Ollama"), "{error}");
    let declared = declared.expect("a declared window replaces the listed one");
    assert_eq!(declared, Some(RunningModel::listed(8192, None)));
    assert_eq!(
        small.context_window(&declared_environment, declared),
        Some(65_536)
    );
}

#[tokio::test]
/// Refuses a too-small window a server other than Ollama enforces, also
/// under a declared window, without advice meant for Ollama.
async fn running_model_refuses_a_small_window_another_server_enforces() {
    // Arrange
    let server = MockServer::start().await;
    mount_models(
        &server,
        ResponseTemplate::new(200)
            .set_body_json(json!({"data": [{"id": "small", "max_model_len": 8192}]})),
    )
    .await;
    let small = ModelSelection::resolve("openai-compatible/small", &environment(&[]))
        .expect("served model");
    let declared_environment =
        local_endpoint(&server, &[("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "65536")]);

    // Act
    let undeclared = running_model(&small, &local_endpoint(&server, &[])).await;
    let declared = running_model(&small, &declared_environment).await;

    // Assert
    let error = undeclared.expect_err("an 8,192-token window is too small");
    assert!(
        error.contains("enforces a 8192-token context window for `small`"),
        "{error}"
    );
    assert!(
        error.contains("Raise the server's context length"),
        "{error}"
    );
    assert!(!error.contains("Ollama"), "{error}");
    assert!(!error.contains("OLLAMA"), "{error}");
    assert_eq!(declared, Err(error));
}

#[tokio::test]
/// Forgets a server's last report once the server answers without a
/// window, so a later failed lookup does not revive it.
async fn running_model_forgets_a_report_the_server_no_longer_gives() {
    // Arrange: the listing states a window once, then none, then fails.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"data": [{"id": "vendor/large", "context_length": 1_048_576}]}),
            ),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": "vendor/large"}]})),
        )
        .up_to_n_times(1)
        .with_priority(2)
        .mount(&server)
        .await;
    mount_models(&server, ResponseTemplate::new(500)).await;
    let large = ModelSelection::resolve("openai-compatible/vendor/large", &environment(&[]))
        .expect("served model");
    let endpoint = local_endpoint(&server, &[]);

    // Act
    let reported = running_model(&large, &endpoint).await;
    let unreported = running_model(&large, &endpoint).await;
    let failed = running_model(&large, &endpoint).await;

    // Assert
    assert_eq!(reported, Ok(Some(RunningModel::listed(1_048_576, None))));
    assert_eq!(unreported, Ok(None));
    assert_eq!(failed, Ok(None));
}

#[tokio::test]
/// Shows the window a turn uses on a loaded Ollama model: the declared one
/// when it is smaller than the loaded one, else the loaded one.
async fn harness_models_show_a_declared_window_below_the_one_ollama_loaded() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/tags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": [{
            "name": "qwen3:latest",
            "details": {"context_length": 40960},
            "capabilities": ["completion", "tools"]
        }]})))
        .mount(&server)
        .await;
    mount_loaded_window(&server, 32_768).await;
    let local_window = |options: Vec<HarnessModelOption>| {
        options
            .into_iter()
            .find(|option| !option.cost.is_paid())
            .map(|option| {
                (
                    option.loaded_context_window,
                    option.configured_context_window,
                )
            })
    };
    let ollama = |declared: &str| {
        environment(&[
            (
                "OPENAI_COMPATIBLE_BASE_URL",
                &format!("{}/v1", server.uri()),
            ),
            ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", declared),
        ])
    };

    // Act
    let smaller = harness_models(&ollama("16384"), |_| false).await;
    let larger = harness_models(&ollama("65536"), |_| false).await;

    // Assert
    assert_eq!(
        local_window(smaller),
        Some((
            Some(16_384),
            Some(ConfiguredContextWindow::Declared(16_384))
        ))
    );
    assert_eq!(local_window(larger), Some((Some(32_768), None)));
}

#[tokio::test]
/// Tells a window the server reports from the declared one and from the
/// default the harness assumes.
async fn harness_models_tell_where_a_local_window_comes_from() {
    // Arrange
    let server = MockServer::start().await;
    mount_models(
        &server,
        ResponseTemplate::new(200).set_body_json(json!({"data": [
            {"id": "listed", "context_length": 1_048_576},
            {"id": "unreported"},
            {"id": "enforced", "max_model_len": 32_768},
            {"id": "malformed", "context_length": 9_000_000_000_u64}
        ]})),
    )
    .await;
    let windows = |options: Vec<HarnessModelOption>| {
        options
            .into_iter()
            .filter(|option| !option.cost.is_paid())
            .map(|option| {
                (
                    option.loaded_context_window,
                    option.configured_context_window,
                )
            })
            .collect::<Vec<_>>()
    };
    let declared_environment =
        local_endpoint(&server, &[("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "40960")]);
    let invalid_environment =
        local_endpoint(&server, &[("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "large")]);

    // Act
    let assumed = harness_models(&local_endpoint(&server, &[]), |_| false).await;
    let declared = harness_models(&declared_environment, |_| false).await;
    let invalid = harness_models(&invalid_environment, |_| false).await;

    // Assert: each row carries the window a turn would use, so a reported
    // one is bounded and a declared one yields to a window the server
    // enforces.
    let default = Some(ConfiguredContextWindow::Default(32_768));
    assert_eq!(
        windows(assumed),
        [
            (Some(1_048_576), None),
            (None, default),
            (Some(32_768), None),
            (Some(2_097_152), None)
        ]
    );
    let declared_window = Some(ConfiguredContextWindow::Declared(40_960));
    assert_eq!(
        windows(declared),
        [
            (Some(40_960), declared_window),
            (None, declared_window),
            (Some(32_768), None),
            (Some(40_960), declared_window)
        ]
    );
    assert_eq!(
        windows(invalid),
        [
            (Some(1_048_576), None),
            (None, None),
            (Some(32_768), None),
            (Some(9_000_000_000), None)
        ]
    );
}

#[tokio::test]
/// Reuses the window a server last reported when a later lookup fails, and
/// keeps a declared window in charge of it.
async fn running_model_reuses_the_last_report_when_a_lookup_fails() {
    // Arrange: the listing answers once, then fails.
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/models"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(
                json!({"data": [{"id": "vendor/large", "context_length": 1_048_576}]}),
            ),
        )
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    mount_models(&server, ResponseTemplate::new(500)).await;
    let never_answering = MockServer::start().await;
    mount_models(&never_answering, ResponseTemplate::new(500)).await;
    let large = ModelSelection::resolve("openai-compatible/vendor/large", &environment(&[]))
        .expect("served model");
    let other = ModelSelection::resolve("openai-compatible/vendor/other", &environment(&[]))
        .expect("served model");
    let undeclared_environment = local_endpoint(&server, &[]);
    let declared_environment =
        local_endpoint(&server, &[("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "40960")]);

    // Act
    let reported = running_model(&large, &undeclared_environment).await;
    let reused = running_model(&large, &undeclared_environment).await;
    let reused_with_a_declared_window = running_model(&large, &declared_environment).await;
    let other_model = running_model(&other, &undeclared_environment).await;
    let other_server = running_model(&large, &local_endpoint(&never_answering, &[])).await;

    // Assert
    let listed = Some(RunningModel::listed(1_048_576, None));
    assert_eq!(reported, Ok(listed));
    assert_eq!(reused, Ok(listed));
    assert_eq!(
        large.context_window(&undeclared_environment, listed),
        Some(1_048_576)
    );
    assert_eq!(reused_with_a_declared_window, Ok(listed));
    assert_eq!(
        large.context_window(&declared_environment, listed),
        Some(40_960)
    );
    assert_eq!(other_model, Ok(None));
    assert_eq!(other_server, Ok(None));
}

#[test]
/// Registers a served model with the window its server runs.
fn openai_compatible_registration_uses_the_running_window() {
    // Arrange
    let selection = ModelSelection::resolve("openai-compatible/qwen3:latest", &environment(&[]))
        .expect("served model");

    // Act
    let registry = selection
        .registry(&environment(&[]), Some(RunningModel::loaded(20_000)))
        .expect("registry");

    // Assert
    let registration = registry.resolve(&selection.key()).expect("registration");
    assert_eq!(
        registration.capabilities().profile.context_window_tokens(),
        20_000
    );
}

#[test]
/// Resolves `openai-compatible` to the served model the environment names
/// and recorded keys for any served model.
fn openai_compatible_selection_names_the_served_model() {
    // Arrange
    let configured = environment(&[("OPENAI_COMPATIBLE_MODEL", " qwen3:latest ")]);

    // Act
    let selection = ModelSelection::resolve("openai-compatible", &configured)
        .expect("a named served model should resolve");
    let chosen = ModelSelection::resolve("openai-compatible/llama3:8b", &configured)
        .expect("a chosen served model should resolve");
    let missing = ModelSelection::resolve("openai-compatible", &environment(&[]))
        .expect_err("an unnamed served model should fail");

    // Assert
    assert_eq!(selection.key(), "openai-compatible/qwen3:latest");
    assert_eq!(chosen.key(), "openai-compatible/llama3:8b");
    assert_eq!(
        ModelSelection::from_key("openai-compatible/llama3.3:70b").map(|other| other.key()),
        Some("openai-compatible/llama3.3:70b".to_string())
    );
    assert_eq!(ModelSelection::from_key("openai-compatible/ "), None);
    assert!(missing.contains("OPENAI_COMPATIBLE_MODEL"), "{missing}");
    assert!(missing.contains("before starting Agentty"), "{missing}");
}

#[test]
/// Registers the OpenAI-compatible model with the profile the environment
/// declares and tool calls but no image input, without an API key, and
/// reports invalid declarations.
fn openai_compatible_registration_uses_the_declared_profile() {
    // Arrange
    let configured = environment(&[
        ("OPENAI_COMPATIBLE_MODEL", "qwen3:latest"),
        ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "40960"),
    ]);
    let invalid_window = environment(&[
        ("OPENAI_COMPATIBLE_MODEL", "qwen3:latest"),
        ("OPENAI_COMPATIBLE_CONTEXT_WINDOW", "lots"),
    ]);
    let selection =
        ModelSelection::resolve("openai-compatible", &configured).expect("served model");

    // Act
    let registry = selection.registry(&configured, None).expect("registry");
    let invalid = selection
        .registry(&invalid_window, None)
        .err()
        .expect("an invalid window should fail");

    // Assert
    let registration = registry.resolve(&selection.key()).expect("registration");
    assert_eq!(
        registration.capabilities().profile.context_window_tokens(),
        40_960
    );
    assert!(registration.capabilities().tool_calls);
    assert!(!registration.capabilities().image_input);
    assert_eq!(
        registration
            .metadata()
            .as_ref()
            .map(ModelMetadata::provider),
        Some("openai_compatible")
    );
    assert!(
        invalid.starts_with("Invalid harness model profile"),
        "{invalid}"
    );
}

#[test]
/// Names the model and endpoint variables, not an optional key, when a
/// keyless provider cannot be configured.
fn openai_compatible_configuration_failures_name_the_model_and_endpoint() {
    // Arrange
    let blank = ModelSelection {
        model: " ".to_string(),
        provider: ModelProvider::OpenAiCompatible,
    };

    // Act
    let error = blank
        .registry(&environment(&[]), None)
        .err()
        .expect("a blank served model should fail");

    // Assert
    assert!(
        error.contains("Check OPENAI_COMPATIBLE_MODEL and OPENAI_COMPATIBLE_BASE_URL"),
        "{error}"
    );
    assert!(!error.contains("OPENAI_COMPATIBLE_API_KEY"), "{error}");
}

#[test]
/// Skips variables whose name or value is not valid Unicode instead of
/// panicking.
fn unicode_environment_skips_invalid_variables() {
    // Arrange
    let invalid = || OsString::from_vec(vec![0x66, 0x6f, 0xff]);
    let variables = [
        (OsString::from("MODEL_API_KEY"), OsString::from("key")),
        (OsString::from("LATIN1_VALUE"), invalid()),
        (invalid(), OsString::from("value")),
    ];

    // Act
    let environment = unicode_environment(variables);

    // Assert
    assert_eq!(
        environment,
        BTreeMap::from([("MODEL_API_KEY".to_string(), "key".to_string())])
    );
}

#[tokio::test]
/// Reports the recorded identity without credentials and refuses requests.
async fn resume_only_model_never_sends_requests() {
    // Arrange
    let metadata = ModelConfiguration::new(ModelProvider::Kimi, "kimi-k3")
        .base_url("http://127.0.0.1:9")
        .client_from_environment(|_| Ok("key".to_string()))
        .expect("kimi client")
        .metadata()
        .clone();
    let model = ResumeOnlyModel {
        metadata: metadata.clone(),
    };
    let schema = output_schema(ProtocolRequestProfile::UtilityPrompt, None).expect("schema");

    // Act
    let error = Model::complete(&model, ModelRequest::new("Hi", schema))
        .await
        .expect_err("resume-only model must not complete");

    // Assert
    assert_eq!(Model::metadata(&model), Some(metadata));
    assert!(error.to_string().contains("can only resume"), "{error}");
}

#[test]
/// Resolves catalog models and rejects mismatched registration keys.
fn model_selection_round_trips_registration_keys() {
    // Arrange
    let selection =
        ModelSelection::resolve("kimi-k3", &environment(&[])).expect("kimi-k3 should resolve");

    // Act
    let key = selection.key();

    // Assert
    assert_eq!(key, "kimi/kimi-k3");
    assert_eq!(ModelSelection::from_key(&key), Some(selection));
    assert_eq!(ModelSelection::from_key("kimi-k3"), None);
    assert_eq!(ModelSelection::from_key("qwen/kimi-k3"), None);
    assert!(ModelSelection::resolve("claude-unlisted", &environment(&[])).is_err());
}

#[test]
/// Routes `chatgpt/<model>` ids only to the `ChatGPT` plan and bare ids only to
/// API-billed providers, so neither silently stands in for the other.
fn chatgpt_selection_never_shares_ids_with_openai() {
    // Arrange
    let environment = environment(&[]);

    // Act
    let plan = ModelSelection::resolve("chatgpt/gpt-6.1-sol", &environment)
        .expect("a plan model should resolve");
    let api =
        ModelSelection::resolve("gpt-6.1-sol", &environment).expect("an API model should resolve");
    let plan_only_bare = ModelSelection::resolve("gpt-6.1-terra", &environment);
    let unknown_plan = ModelSelection::resolve("chatgpt/kimi-k3", &environment);

    // Assert
    assert_eq!(plan.provider, ModelProvider::ChatGpt);
    assert_eq!(plan.model, "gpt-6.1-sol");
    assert_eq!(plan.key(), "chatgpt/gpt-6.1-sol");
    assert_eq!(api.provider, ModelProvider::OpenAi);
    assert_eq!(api.key(), "openai/gpt-6.1-sol");
    assert!(plan_only_bare.is_err());
    assert_eq!(
        unknown_plan,
        Err("The harness does not serve model `chatgpt/kimi-k3`.".to_string())
    );
    assert_eq!(ModelSelection::from_key(&plan.key()), Some(plan));
    assert_eq!(ModelSelection::from_key(&api.key()), Some(api));
    assert_eq!(ModelSelection::from_key("openai/gpt-6.1-terra"), None);
    assert_eq!(ModelSelection::from_key("chatgpt/kimi-k3"), None);
}

#[test]
/// Resolves recorded registration keys whose model the catalog no longer
/// lists, keeping the key they were recorded under.
fn recorded_keys_resolve_without_the_catalog() {
    // Arrange
    let keys = [
        "kimi/kimi-k2.6",
        "chatgpt/gpt-5.6-terra",
        "openai/gpt-5.6-terra",
        "kimi/kimi-k3",
    ];

    // Act
    let resolved = keys.map(ModelSelection::from_recorded_key);

    // Assert
    for (key, selection) in keys.iter().zip(&resolved) {
        assert_eq!(
            selection.as_ref().map(ModelSelection::key).as_deref(),
            Some(*key)
        );
    }
    assert_eq!(
        resolved[0].as_ref().map(|it| it.provider),
        Some(ModelProvider::Kimi)
    );
    assert_eq!(
        resolved[1].as_ref().map(|it| it.model.as_str()),
        Some("gpt-5.6-terra")
    );
    assert_eq!(ModelSelection::from_recorded_key("kimi-k2.6"), None);
    assert_eq!(
        ModelSelection::from_recorded_key("moonshot/kimi-k2.6"),
        None
    );
    assert_eq!(ModelSelection::from_recorded_key("kimi/ "), None);
}

#[test]
/// Resolves each picked GPT-6.2 model to the provider its id names and to
/// that provider's catalog entry, so a plan pick never bills API credits.
fn gpt_6_2_picks_resolve_to_their_provider_and_catalog_entry() {
    // Arrange
    let environment = environment(&[]);
    let cases = [
        (
            AgentModel::ChatGptGpt62Sol,
            ModelProvider::ChatGpt,
            "gpt-6.2-sol",
        ),
        (
            AgentModel::ChatGptGpt62Astra,
            ModelProvider::ChatGpt,
            "gpt-6.2-astra",
        ),
        (AgentModel::Gpt62Sol, ModelProvider::OpenAi, "gpt-6.2-sol"),
        (
            AgentModel::Gpt62Astra,
            ModelProvider::OpenAi,
            "gpt-6.2-astra",
        ),
    ];

    for (picked, provider, model) in cases {
        // Act
        let selection = ModelSelection::resolve(picked.as_str(), &environment)
            .expect("a GPT-6.2 pick should resolve");

        // Assert
        assert_eq!(selection.provider, provider, "{picked:?}");
        assert_eq!(selection.model, model, "{picked:?}");
        assert_eq!(
            selection.catalog_spec(),
            provider.model_spec(model),
            "{picked:?}"
        );
        assert!(selection.catalog_spec().is_some(), "{picked:?}");
        assert_eq!(
            ModelSelection::model_id_of(&selection.key()),
            picked.as_str()
        );
    }
}

#[test]
/// Resolves each picked `DeepSeek` model to the `DeepSeek` provider and its
/// catalog entry, and round-trips its registration key to the picked id.
fn deepseek_picks_resolve_to_the_deepseek_provider_and_catalog_entry() {
    // Arrange
    let environment = environment(&[]);
    let cases = [
        (AgentModel::DeepSeekV4Pro, DEEPSEEK_V4_PRO),
        (AgentModel::DeepSeekFlash, DEEPSEEK_FLASH),
    ];

    for (picked, model) in cases {
        // Act
        let selection = ModelSelection::resolve(picked.as_str(), &environment)
            .expect("a DeepSeek pick should resolve");

        // Assert
        assert_eq!(selection.provider, ModelProvider::DeepSeek, "{picked:?}");
        assert_eq!(selection.model, model, "{picked:?}");
        assert!(selection.catalog_spec().is_some(), "{picked:?}");
        assert_eq!(
            ModelSelection::model_id_of(&selection.key()),
            picked.as_str()
        );
    }
}

#[tokio::test]
/// Marks the `DeepSeek` models ready once a `DeepSeek` key is stored, and
/// asks for that key otherwise.
async fn harness_models_gate_deepseek_on_its_api_key() {
    // Arrange
    let base_url = unreachable_base_url();
    let without_key = environment(&[("OPENAI_COMPATIBLE_BASE_URL", &base_url)]);
    let with_key = environment(&[
        ("DEEPSEEK_API_KEY", "key"),
        ("OPENAI_COMPATIBLE_BASE_URL", &base_url),
    ]);
    let deepseek_statuses = |options: Vec<HarnessModelOption>| {
        options
            .into_iter()
            .filter(|option| option.provider == "DeepSeek")
            .map(|option| (option.model, option.status))
            .collect::<Vec<_>>()
    };

    // Act
    let missing = deepseek_statuses(harness_models(&without_key, |_| false).await);
    let configured = deepseek_statuses(harness_models(&with_key, |_| false).await);

    // Assert
    let required = HarnessModelStatus::ApiKeyRequired("deepseek");
    assert_eq!(
        missing,
        [
            (AgentModel::DeepSeekV4Pro, required),
            (AgentModel::DeepSeekFlash, required),
        ]
    );
    assert_eq!(
        configured,
        [
            (AgentModel::DeepSeekV4Pro, HarnessModelStatus::Ready),
            (AgentModel::DeepSeekFlash, HarnessModelStatus::Ready),
        ]
    );
}

#[test]
/// Resolves each picked GLM, `MiniMax`, Tencent, and Gemini model to its
/// provider and catalog entry, and round-trips its registration key to the
/// picked id. Gemini 4 Neon shares its id with Antigravity's model, which
/// the harness serves only through the Gemini API.
fn glm_minimax_tencent_and_gemini_picks_resolve_to_their_provider_and_catalog_entry() {
    // Arrange
    let environment = environment(&[]);
    let cases = [
        (AgentModel::Glm53, ModelProvider::Zai, GLM_5_3),
        (AgentModel::Glm53Flash, ModelProvider::Zai, GLM_5_3_FLASH),
        (
            AgentModel::MiniMaxM31Flash,
            ModelProvider::MiniMax,
            MINIMAX_M3_1_FLASH,
        ),
        (AgentModel::Hy4Flash, ModelProvider::Tencent, HY4_FLASH),
        (
            AgentModel::Gemini4Neon,
            ModelProvider::Gemini,
            GEMINI_4_NEON,
        ),
        (
            AgentModel::Gemini4Carbon,
            ModelProvider::Gemini,
            GEMINI_4_CARBON,
        ),
    ];

    for (picked, provider, model) in cases {
        // Act
        let selection = ModelSelection::resolve(picked.as_str(), &environment)
            .expect("a cataloged pick should resolve");

        // Assert
        assert_eq!(selection.provider, provider, "{picked:?}");
        assert_eq!(selection.model, model, "{picked:?}");
        assert!(selection.catalog_spec().is_some(), "{picked:?}");
        assert_eq!(
            ModelSelection::model_id_of(&selection.key()),
            picked.as_str()
        );
    }
}

#[tokio::test]
/// Marks the GLM, `MiniMax`, Tencent, and Gemini models ready once their
/// provider's key is stored, and asks for that key otherwise, each provider
/// on its own.
async fn harness_models_gate_glm_minimax_tencent_and_gemini_on_their_api_keys() {
    // Arrange
    let base_url = unreachable_base_url();
    let cases = [
        (
            "ZAI_API_KEY",
            "zai",
            vec![AgentModel::Glm53, AgentModel::Glm53Flash],
        ),
        (
            "MINIMAX_API_KEY",
            "minimax",
            vec![AgentModel::MiniMaxM31Flash],
        ),
        ("TOKENHUB_API_KEY", "tencent", vec![AgentModel::Hy4Flash]),
        (
            "GEMINI_API_KEY",
            "gemini",
            vec![AgentModel::Gemini4Neon, AgentModel::Gemini4Carbon],
        ),
    ];
    let statuses_of = |options: Vec<HarnessModelOption>, models: &[AgentModel]| {
        options
            .into_iter()
            .filter(|option| models.contains(&option.model))
            .map(|option| (option.model, option.status))
            .collect::<Vec<_>>()
    };
    let without_keys = environment(&[("OPENAI_COMPATIBLE_BASE_URL", &base_url)]);
    let missing_options = harness_models(&without_keys, |_| false).await;

    for (variable, provider, models) in cases {
        let with_key = environment(&[(variable, "key"), ("OPENAI_COMPATIBLE_BASE_URL", &base_url)]);

        // Act
        let missing = statuses_of(missing_options.clone(), &models);
        let configured_options = harness_models(&with_key, |_| false).await;
        let configured = statuses_of(configured_options.clone(), &models);
        let others_ready = configured_options
            .iter()
            .filter(|option| !models.contains(&option.model))
            .any(|option| option.status == HarnessModelStatus::Ready);

        // Assert
        let required = HarnessModelStatus::ApiKeyRequired(provider);
        assert_eq!(
            missing,
            models
                .iter()
                .map(|model| (*model, required))
                .collect::<Vec<_>>(),
            "{provider}"
        );
        assert_eq!(
            configured,
            models
                .iter()
                .map(|model| (*model, HarnessModelStatus::Ready))
                .collect::<Vec<_>>(),
            "{provider}"
        );
        assert!(!others_ready, "{variable} readies only {provider} models");
    }
}

#[test]
/// Asks for sign-in, not an API key, when the `ChatGPT` plan has none stored.
fn chatgpt_registration_without_sign_in_names_the_login_command() {
    // Arrange
    let directory = tempfile::tempdir().expect("auth directory");
    let missing = directory.path().join("chatgpt.json");
    let environment = environment(&[("CHATGPT_AUTH_FILE", missing.to_str().expect("UTF-8"))]);
    let selection =
        ModelSelection::resolve("chatgpt/gpt-6-luna", &environment).expect("plan model");

    // Act
    let error = selection
        .registry(&environment, None)
        .err()
        .expect("a missing sign-in should fail");

    // Assert
    assert!(
        error.starts_with("Cannot use harness model `gpt-6-luna`"),
        "{error}"
    );
    assert!(
        error.ends_with("Run `ag-harness login chatgpt`, then retry."),
        "{error}"
    );
    assert!(!error.contains("OPENAI_API_KEY"), "{error}");
}

#[test]
/// Resumes a ChatGPT-plan session without a stored sign-in.
fn chatgpt_resume_only_harness_needs_no_sign_in() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree");
    let real_path = std::env::var("PATH").expect("test PATH should be set");
    let environment = environment(&[("PATH", &real_path)]);
    let repository = repository(worktree.path(), &environment).expect("repository");
    let selection =
        ModelSelection::resolve("chatgpt/gpt-6.1-sol", &environment).expect("plan model");
    let context = HarnessContext {
        approval: None,
        compacts: false,
        delegate_model: None,
        sandbox: SESSION_SANDBOX,
        summary_model: None,
        environment: &environment,
        instruction_files: true,
        reasoning_level: ReasoningLevel::Medium,
        repository: &repository,
        running_model: None,
    };

    // Act
    let harness = selection.resume_only_harness(&context, |_: LifecycleEvent| {});

    // Assert
    let harness = harness.expect("resume-only harness");
    let registration = harness.model_registration().expect("registration");
    assert_eq!(registration.identity().key(), "chatgpt/gpt-6.1-sol");
    assert_eq!(registration.identity().revision(), "agentty-native-2");
    assert!(registration.capabilities().tool_calls);
}

#[test]
/// Resumes a session recorded on a served model with a placeholder for its
/// key alone, leaving the provider's other settings at their defaults.
fn served_model_resume_only_harness_keeps_provider_settings_at_their_defaults() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree");
    let real_path = std::env::var("PATH").expect("test PATH should be set");
    let environment = environment(&[("PATH", &real_path)]);
    let repository = repository(worktree.path(), &environment).expect("repository");
    let selection = ModelSelection::resolve("openai-compatible/qwen3:latest", &environment)
        .expect("served model");
    let context = HarnessContext {
        approval: None,
        compacts: false,
        delegate_model: None,
        sandbox: SESSION_SANDBOX,
        summary_model: None,
        environment: &environment,
        instruction_files: true,
        reasoning_level: ReasoningLevel::Medium,
        repository: &repository,
        running_model: None,
    };

    // Act
    let harness = selection.resume_only_harness(&context, |_: LifecycleEvent| {});

    // Assert
    let harness = harness.expect("resume-only harness");
    let registration = harness.model_registration().expect("registration");
    assert_eq!(
        registration.identity().key(),
        "openai-compatible/qwen3:latest"
    );
}

#[test]
/// Registers each served model under the current revision with its declared
/// context profile: the provider catalog's where it declares one, Agentty's
/// for the others, and the conservative fallback for uncataloged models.
/// Every model declares tool calls, and all but the text-only Qwen3.7-Flash
/// and the text-only `DeepSeek` V4 Pro and GLM-5.3 declare image input.
/// Metered models carry their list prices and `ChatGPT` plan models none.
fn registrations_declare_revision_profiles_and_capabilities() {
    // Arrange
    let (_directory, auth_file) = signed_in_auth_file();
    let environment = environment(&[
        ("DASHSCOPE_API_KEY", "key"),
        ("DASHSCOPE_BASE_URL", "http://qwen"),
        ("DEEPSEEK_API_KEY", "key"),
        ("ANTHROPIC_API_KEY", "key"),
        ("KIMI_API_KEY", "key"),
        ("KIMI_BASE_URL", "http://kimi"),
        ("MODEL_API_KEY", "key"),
        ("OPENAI_API_KEY", "sk-key"),
        ("CHATGPT_AUTH_FILE", &auth_file),
        ("MINIMAX_API_KEY", "key"),
        ("TOKENHUB_API_KEY", "key"),
        ("GEMINI_API_KEY", "key"),
        ("ZAI_API_KEY", "key"),
    ]);
    let models = ModelProvider::all().iter().flat_map(|provider| {
        provider
            .known_models()
            .iter()
            .map(move |model| (*provider, *model))
    });

    // Act / Assert
    for (provider, model) in models {
        let id = if provider == ModelProvider::ChatGpt {
            format!("chatgpt/{model}")
        } else {
            model.to_string()
        };
        let selection = ModelSelection::resolve(&id, &environment).expect("served model");
        let registry = selection.registry(&environment, None).expect("registry");
        let registration = registry.resolve(&selection.key()).expect("registration");
        // The harness catalog's own profile wins over Agentty's fitted one.
        let expected = provider
            .declared_profile(model, |_| Err(std::env::VarError::NotPresent))
            .expect("hosted catalog profiles read no environment")
            .or_else(|| {
                AgentModel::parse_persisted(&id)
                    .ok()
                    .and_then(model_profile::declared)
            })
            .unwrap_or(FALLBACK_MODEL_PROFILE);
        assert_eq!(registration.identity().key(), selection.key());
        assert_eq!(registration.identity().revision(), "agentty-native-2");
        let spec = registration.catalog_spec().expect("catalog entry");
        assert_eq!(spec.id().as_str(), selection.key());
        // A metered model carries the catalog's list prices, so the harness
        // prices its requests; a plan-billed model has none.
        assert_eq!(spec.pricing(), provider.pricing(model), "{model}");
        assert_eq!(
            spec.pricing().is_some(),
            provider != ModelProvider::ChatGpt,
            "{model}"
        );
        assert_eq!(spec.max_concurrency(), None, "runs stay uncapped");
        // The catalog's output limit sizes each request's output bound.
        assert_eq!(
            spec.max_output(),
            selection
                .catalog_spec()
                .and_then(|catalog| catalog.max_output()),
            "{model}"
        );
        assert_eq!(registration.capabilities().profile, expected, "{model}");
        assert!(registration.capabilities().tool_calls, "{model}");
        assert_eq!(
            registration.capabilities().image_input,
            !matches!(model, "qwen3.7-flash" | "deepseek-v4-pro" | "glm-5.3"),
            "{model}"
        );
    }
    let sol = ModelSelection::resolve("gpt-6.1-sol", &environment).expect("served model");
    let sol_registry = sol.registry(&environment, None).expect("registry");
    let sol_profile = sol_registry
        .resolve("openai/gpt-6.1-sol")
        .expect("registration")
        .capabilities()
        .profile;
    assert_ne!(
        Some(sol_profile),
        model_profile::declared(AgentModel::Gpt61Sol),
        "the harness must not reuse the Codex app-server compaction profile"
    );
    assert_eq!(FALLBACK_MODEL_PROFILE.context_window_tokens(), 128_000);
    assert_eq!(FALLBACK_MODEL_PROFILE.reserved_tokens(), 49_673);
    assert_eq!(FALLBACK_MODEL_PROFILE.input_token_budget(), 78_327);
}

#[tokio::test]
/// Places each session database in its own directory and rejects paths.
async fn session_database_uses_one_directory_per_session() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let config = NativeHarnessConfig::new(data_root.path().to_path_buf());

    // Act
    let database = config.session_database("session-1").await;

    // Assert
    assert_eq!(
        database,
        Ok(data_root.path().join("session-1").join("harness.db"))
    );
    assert!(data_root.path().join("session-1").is_dir());
    for invalid in ["", ".", "..", "a/b", "a\\b"] {
        assert!(config.session_database(invalid).await.is_err(), "{invalid}");
    }
    assert!(!config.environment().is_empty());
}

#[tokio::test]
/// Reads no turns for a session without harness history, rejects paths,
/// and reports history it cannot open.
async fn session_transcript_reads_only_existing_history() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let config = NativeHarnessConfig::new(data_root.path().to_path_buf());
    let other_session = data_root.path().join("other").join("harness.db");
    std::fs::create_dir_all(other_session.parent().expect("session directory"))
        .expect("session directory");
    SqliteStore::open(&other_session)
        .await
        .expect("empty session database");
    let corrupt = data_root.path().join("corrupt").join("harness.db");
    std::fs::create_dir_all(corrupt.parent().expect("session directory"))
        .expect("session directory");
    std::fs::write(&corrupt, "not a database").expect("corrupt database");

    // Act
    let missing = config.session_transcript("missing").await;
    let unknown = config.session_transcript("other").await;
    let unreadable = config.session_transcript("corrupt").await;

    // Assert
    assert_eq!(missing, Ok(Vec::new()));
    assert!(!data_root.path().join("missing").exists());
    assert_eq!(unknown, Ok(Vec::new()));
    assert!(
        unreadable
            .expect_err("a corrupt database should fail")
            .contains("Failed to open the harness session history")
    );
    for invalid in ["", ".", "..", "a/b"] {
        assert!(
            config.session_transcript(invalid).await.is_err(),
            "{invalid}"
        );
    }
}

#[tokio::test]
/// Reports a session directory that cannot be created.
async fn session_database_reports_directory_failures() {
    // Arrange
    let data_root = tempfile::NamedTempFile::new().expect("file in place of a directory");
    let config = NativeHarnessConfig::new(data_root.path().to_path_buf());

    // Act
    let database = config.session_database("session-1").await;

    // Assert
    assert!(
        database
            .expect_err("a file root should fail")
            .contains("Failed to create the harness session directory")
    );
}

#[test]
/// Grants essentials first and withholds provider keys and endpoints.
fn bash_environment_orders_essentials_and_drops_provider_variables() {
    // Arrange
    let environment = environment(&[
        ("AAA", "first"),
        ("ANTHROPIC_API_KEY", "secret"),
        ("ANTHROPIC_BASE_URL", "https://proxy.example/v1"),
        ("CHATGPT_AUTH_FILE", "/home/test/chatgpt.json"),
        ("CLAUDE_CODE_OAUTH_TOKEN", "secret"),
        ("DASHSCOPE_API_KEY", "secret"),
        ("DEEPSEEK_BASE_URL", "https://deepseek.example"),
        ("GEMINI_API_KEY", "secret"),
        ("GEMINI_BASE_URL", "https://gemini.example/v1beta/openai"),
        ("HOME", "/home/test"),
        ("KIMI_BASE_URL", "http://kimi"),
        ("MINIMAX_API_KEY", "secret"),
        ("MINIMAX_BASE_URL", "https://minimax.example/anthropic"),
        ("MODEL_API_KEY", "secret"),
        ("OPENAI_API_KEY", "secret"),
        ("OPENAI_BASE_URL", "https://proxy.example/v1"),
        ("OPENAI_COMPATIBLE_API_KEY", "secret"),
        ("PATH", "/usr/bin"),
        ("TOKENHUB_BASE_URL", "https://tokenhub.example/v1"),
        ("ZAI_API_KEY", "secret"),
    ]);

    // Act
    let granted = bash_environment(&environment)
        .into_iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(granted, ["PATH", "HOME", "AAA"]);
}

#[test]
/// Keeps tool-critical variables within the harness grant limit when the host
/// environment exceeds it.
fn bash_environment_prioritizes_tool_variables_in_large_environments() {
    // Arrange
    let mut environment = (0..100)
        .map(|index| (format!("AAA_{index:03}"), "value".to_string()))
        .collect::<BTreeMap<_, _>>();
    environment.insert("SSH_AUTH_SOCK".to_string(), "/tmp/agent.sock".to_string());
    environment.insert("XDG_CACHE_HOME".to_string(), "/tmp/cache".to_string());

    // Act
    let granted = bash_environment(&environment)
        .into_iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(granted[..2], ["SSH_AUTH_SOCK", "XDG_CACHE_HOME"]);
    assert_eq!(granted.len(), 102);
}

#[test]
/// Grants a writer turn exactly the host variables a chat turn gets, with
/// its build job caps in place of host values of their names, even when the
/// host environment exceeds the harness grant limit.
fn writer_and_chat_turns_grant_the_same_host_variables() {
    // Arrange
    let mut environment = (0..100)
        .map(|index| (format!("AAA_{index:03}"), "value".to_string()))
        .collect::<BTreeMap<_, _>>();
    environment.insert("CARGO_BUILD_JOBS".to_string(), "64".to_string());
    environment.insert("PATH".to_string(), "/usr/bin".to_string());
    let sandbox = CommandSandbox::new(
        Path::new("/data-root"),
        PathBuf::from("/data-root/session-1/tmp"),
        &environment,
    );
    let tool_environment = ToolEnvironment::with_build_jobs(
        std::num::NonZeroUsize::new(4).expect("job cap"),
        |name| environment.get(name).cloned(),
    );
    let policy = |tool_environment: &ToolEnvironment| {
        RunOptions::new(
            session_schema(),
            PermissionMode::AutoEdit,
            &environment,
            tool_environment,
            &sandbox,
            false,
        )
        .expect("options")
        .bash
        .expect("bash")
    };

    // Act
    let chat = policy(&ToolEnvironment::default());
    let writer = policy(&tool_environment);

    // Assert
    let chat_with_caps = tool_environment.iter().fold(chat, |config, (name, value)| {
        config
            .with_reserved_environment(name.to_string(), value.to_string())
            .expect("reserved grant")
    });
    assert_eq!(writer, chat_with_caps);
    assert_eq!(tool_environment.get("CARGO_BUILD_JOBS"), Some("4"));
}

#[test]
/// Skips a build job cap the harness rejects, as it skips host variables,
/// so a writer turn whose `MAKEFLAGS` would overflow the shared
/// environment bound still runs, with its other caps.
fn writer_turns_skip_a_cap_past_the_environment_bound() {
    // Arrange
    let environment = BTreeMap::from([
        (
            "MAKEFLAGS".to_string(),
            format!("{} -j16", "-k ".repeat(30_000)),
        ),
        ("PATH".to_string(), "/usr/bin".to_string()),
    ]);
    let sandbox = CommandSandbox::new(
        Path::new("/data-root"),
        PathBuf::from("/data-root/session-1/tmp"),
        &environment,
    );
    let tool_environment = ToolEnvironment::with_build_jobs(
        std::num::NonZeroUsize::new(4).expect("job cap"),
        |name| environment.get(name).cloned(),
    );
    let policy = |tool_environment: &ToolEnvironment| {
        RunOptions::new(
            session_schema(),
            PermissionMode::AutoEdit,
            &environment,
            tool_environment,
            &sandbox,
            false,
        )
        .map(|options| options.bash.expect("bash"))
    };

    // Act
    let chat = policy(&ToolEnvironment::default()).expect("chat turn runs");
    let writer = policy(&tool_environment);

    // Assert
    let chat_with_counts = tool_environment
        .iter()
        .filter(|(name, _)| *name != "MAKEFLAGS")
        .fold(chat, |config, (name, value)| {
            config
                .with_reserved_environment(name.to_string(), value.to_string())
                .expect("reserved grant")
        });
    assert!(tool_environment.get("MAKEFLAGS").is_some());
    assert_eq!(writer, Ok(chat_with_counts));
}

#[tokio::test]
/// Gives each session one stable temporary directory beside its harness
/// database, and rejects invalid session ids.
async fn session_sandbox_keeps_one_temporary_directory_per_session() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let workspace = tempfile::tempdir().expect("workspace");
    let config = NativeHarnessConfig::new(data_root.path().to_path_buf());
    let host_home = tempfile::tempdir().expect("host home");
    let environment =
        BTreeMap::from([("HOME".to_string(), host_home.path().display().to_string())]);
    let sandbox = |session_id, host_caches| {
        config.session_sandbox(
            session_id,
            workspace.path(),
            None,
            host_caches,
            &environment,
        )
    };

    // Act
    let first = sandbox("session-1", HostCacheSharing::PerSession).await;
    let second = sandbox("session-1", HostCacheSharing::PerSession).await;
    let other = sandbox("session-2", HostCacheSharing::PerSession).await;
    let invalid = sandbox("a/b", HostCacheSharing::PerSession).await;
    let shared = sandbox("session-1", HostCacheSharing::Shared).await;

    // Assert
    let policy = |sandbox: CommandSandbox| {
        RunOptions::new(
            session_schema(),
            PermissionMode::AutoEdit,
            &environment,
            &ToolEnvironment::default(),
            &sandbox,
            false,
        )
        .expect("options")
        .bash
    };
    let first = policy(first.expect("first sandbox"));
    assert_eq!(first, policy(second.expect("second sandbox")));
    assert_ne!(first, policy(other.expect("other session sandbox")));
    assert!(data_root.path().join("session-1/tmp/cargo").is_dir());
    assert!(invalid.is_err());
    // Sharing the host's caches keeps the directory and changes the
    // policy revision, since the cache variables name other places.
    let shared = format!("{:?}", policy(shared.expect("shared sandbox")));
    assert!(
        shared.contains("agentty-native-sandbox-1-host-caches"),
        "{shared}"
    );
    assert!(!format!("{first:?}").contains("host-caches"));
}

#[tokio::test]
/// Runs a host command in the session worktree with the session's sandbox
/// and temporary directory, reporting its exit code, output, and sandbox
/// state, and rejects what cannot run at all.
async fn run_session_command_runs_in_the_session_sandbox_and_reports_failures() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let workspace = tempfile::tempdir().expect("workspace");
    let git = |arguments: &[&str]| {
        let status = std::process::Command::new("git")
            .args(arguments)
            .current_dir(workspace.path())
            .output()
            .expect("git")
            .status;
        assert!(status.success(), "git {arguments:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    let path = std::env::var("PATH").expect("PATH");
    let config = NativeHarnessConfig::with_environment(data_root.path().to_path_buf(), move || {
        BTreeMap::from([("PATH".to_string(), path.clone())])
    });
    let request = |command: &str, session_id: &str| SessionCommandRequest {
        command: command.to_string(),
        folder: workspace.path().to_path_buf(),
        scope: CommandScope::Session {
            host_caches: HostCacheSharing::PerSession,
            session_id: session_id.to_string(),
        },
    };

    // Act
    let output = config
        .run_session_command(request(
            "printf out; printf err >&2; printf %s \"$TMPDIR\" > tmpdir; printf %s \
             \"${AGENTTY_SANDBOX-unmarked}\" > marker; exit 4",
            "session-1",
        ))
        .await
        .expect("command runs");
    let invalid_command = config.run_session_command(request(" ", "session-1")).await;
    let invalid_session = config.run_session_command(request("true", "a/b")).await;
    let invalid_folder = config
        .run_session_command(SessionCommandRequest {
            folder: data_root.path().join("missing"),
            ..request("true", "session-1")
        })
        .await;

    // Assert
    assert_eq!(output.exit_code, Some(4));
    assert_eq!(output.output, "out\nerr");
    // Unit tests register no sandbox helper, so the session falls back.
    assert!(matches!(
        output.sandbox,
        TurnNotice::SandboxUnavailable { .. }
    ));
    let temporary = std::fs::read_to_string(workspace.path().join("tmpdir")).expect("TMPDIR");
    assert!(temporary.ends_with("session-1/tmp"), "{temporary}");
    // Only commands inside the sandbox are told they run there.
    let marker = std::fs::read_to_string(workspace.path().join("marker")).expect("marker");
    assert_eq!(marker, "unmarked");
    assert!(
        invalid_command
            .expect_err("blank command")
            .contains("Invalid session command")
    );
    assert!(invalid_session.is_err());
    assert!(invalid_folder.is_err());
}

#[tokio::test]
/// Refuses a workspace command where the native sandbox cannot run, as in
/// unit tests, which register no sandbox helper, instead of running it on
/// the host.
async fn run_session_command_runs_workspace_commands_only_in_the_sandbox() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let workspace = tempfile::tempdir().expect("workspace");
    let initialized = std::process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .current_dir(workspace.path())
        .output()
        .expect("git")
        .status;
    assert!(initialized.success());
    let path = std::env::var("PATH").expect("PATH");
    let config = NativeHarnessConfig::with_environment(data_root.path().to_path_buf(), move || {
        BTreeMap::from([("PATH".to_string(), path.clone())])
    });

    // Act
    let result = config
        .run_session_command(SessionCommandRequest {
            command: "printf %s \"$TMPDIR\" > tmpdir; printf done".to_string(),
            folder: workspace.path().to_path_buf(),
            scope: CommandScope::Workspace,
        })
        .await;

    // Assert
    let error = result.expect_err("the workspace scope refuses without the sandbox");
    assert!(error.contains("native sandbox unavailable"), "{error}");
    assert!(!workspace.path().join("tmpdir").exists());
}

#[tokio::test]
/// Gives session commands the session's sandbox, which falls back to
/// running without it, and workspace commands a fresh utility sandbox,
/// which refuses where the native sandbox cannot run.
async fn command_sandbox_selects_the_policy_of_each_scope() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let workspace = tempfile::tempdir().expect("workspace");
    let config = NativeHarnessConfig::new(data_root.path().to_path_buf());
    let environment = BTreeMap::new();
    let session = CommandScope::Session {
        host_caches: HostCacheSharing::PerSession,
        session_id: "session-1".to_string(),
    };

    // Act
    let (_, session_policy, session_directory) = config
        .command_sandbox(&session, workspace.path(), &environment)
        .await
        .expect("session sandbox");
    let (_, workspace_policy, workspace_directory) = config
        .command_sandbox(&CommandScope::Workspace, workspace.path(), &environment)
        .await
        .expect("workspace sandbox");

    // Assert
    assert_eq!(session_policy, SESSION_SANDBOX);
    assert!(session_directory.is_none());
    assert_eq!(workspace_policy, UTILITY_SANDBOX);
    assert_eq!(
        workspace_directory
            .expect("workspace temporary directory")
            .path()
            .parent(),
        Some(data_root.path().join(".utility").as_path())
    );
}

#[tokio::test]
/// Gives each utility prompt a fresh temporary directory, removed when the
/// prompt ends; the first prompt of a process removes those an earlier
/// process left behind; a data root that cannot hold one is reported.
async fn utility_sandbox_creates_a_temporary_directory_per_prompt() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let stale = data_root.path().join(".utility/run-stale");
    std::fs::create_dir_all(&stale).expect("stale directory");
    let workspace = tempfile::tempdir().expect("workspace");
    let config = NativeHarnessConfig::new(data_root.path().to_path_buf());
    let file_root = tempfile::NamedTempFile::new().expect("file in place of a directory");
    let unusable = NativeHarnessConfig::new(file_root.path().to_path_buf());
    let environment = BTreeMap::new();

    // Act
    let (_sandbox, first) = config
        .utility_sandbox(workspace.path(), &environment)
        .await
        .expect("first utility sandbox");
    std::fs::create_dir_all(&stale).expect("directory of a running prompt");
    let (_sandbox, second) = config
        .utility_sandbox(workspace.path(), &environment)
        .await
        .expect("second utility sandbox");
    let failure = unusable
        .utility_sandbox(workspace.path(), &environment)
        .await;

    // Assert
    let first_path = first.path().to_path_buf();
    assert_eq!(
        first_path.parent(),
        Some(data_root.path().join(".utility").as_path())
    );
    assert_ne!(first_path, second.path());
    assert!(stale.is_dir(), "only the first prompt of a process sweeps");
    drop(first);
    assert!(!first_path.exists());
    assert!(
        failure
            .err()
            .expect("a file root should fail")
            .contains("Failed to create the harness temporary directory")
    );
}

#[tokio::test]
/// Reports a session temporary directory that cannot be created.
async fn session_sandbox_reports_temporary_directory_failures() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::create_dir_all(data_root.path().join("session-1")).expect("session directory");
    std::fs::write(data_root.path().join("session-1/tmp"), "").expect("file in place");
    let config = NativeHarnessConfig::new(data_root.path().to_path_buf());

    // Act
    let failure = config
        .session_sandbox(
            "session-1",
            workspace.path(),
            None,
            HostCacheSharing::PerSession,
            &BTreeMap::new(),
        )
        .await;

    // Assert
    assert!(
        failure
            .err()
            .expect("a file in place of the directory should fail")
            .contains("Failed to create the harness temporary directory")
    );
}

#[tokio::test]
/// Copies from the Cargo cache of the session's project, kept under the
/// host's cache root and keyed by the main checkout, into the session's
/// `CARGO_HOME`, and copies nothing for a host that keeps no cache.
async fn session_sandbox_copies_from_the_project_cargo_cache() {
    // Arrange
    let data_root = tempfile::tempdir().expect("data root");
    let cache_root = tempfile::tempdir().expect("cache root");
    let workspace = tempfile::tempdir().expect("workspace");
    let main_checkout = Path::new("/projects/main");
    let key = hex::encode(Sha256::digest(main_checkout.as_os_str().as_encoded_bytes()));
    let cache = cache_root.path().join(&key[..32]);
    let archive = "registry/cache/index.crates.io-1/leaf-1.0.0.crate";
    std::fs::create_dir_all(cache.join("home/registry/cache/index.crates.io-1")).expect("cache");
    std::fs::write(cache.join("home").join(archive), "crate").expect("archive");
    std::fs::write(
        cache.join("generation"),
        format!("agentty-cargo-cache 3\n1\nvariant\nfile {archive}\n"),
    )
    .expect("generation");
    std::fs::write(
        workspace.path().join("Cargo.lock"),
        format!(
            "version = 4\n\n[[package]]\nname = \"leaf\"\nversion = \"1.0.0\"\nsource = \
             \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"{}\"\n",
            hex::encode(Sha256::digest("crate"))
        ),
    )
    .expect("lockfile");
    let without_cache = NativeHarnessConfig::new(data_root.path().to_path_buf());
    let config = without_cache
        .clone()
        .with_trusted_cargo_cache(cache_root.path().to_path_buf());
    let environment = BTreeMap::new();
    let copy = data_root.path().join("session-1/tmp/cargo").join(archive);

    // Act
    without_cache
        .session_sandbox(
            "session-1",
            workspace.path(),
            Some(main_checkout),
            HostCacheSharing::PerSession,
            &environment,
        )
        .await
        .expect("sandbox without cache");
    let copied_without_cache = copy.exists();
    config
        .session_sandbox(
            "session-1",
            workspace.path(),
            Some(main_checkout),
            HostCacheSharing::PerSession,
            &environment,
        )
        .await
        .expect("sandbox");

    // Assert
    assert!(!copied_without_cache);
    assert_eq!(
        std::fs::read_to_string(&copy).expect("copied archive"),
        "crate"
    );
    assert!(std::fs::symlink_metadata(&copy).expect("copy").is_file());
}

#[test]
/// Withholds credential-like variables from commands, whatever their case,
/// and keeps ordinary ones.
fn bash_environment_drops_credentials() {
    // Arrange
    let credentials = [
        "AWS_ACCESS_KEY_ID",
        "AWS_PROFILE",
        "CARGO_REGISTRY_TOKEN",
        "DATABASE_URL",
        "GEMINI_API_KEY",
        "GH_TOKEN",
        "GITHUB_TOKEN",
        "GITLAB_TOKEN",
        "GOOGLE_API_KEY",
        "HF_TOKEN",
        "NPM_TOKEN",
        "SENTRY_DSN",
        "app_secret",
        "DB_PASSWORD",
        "SMTP_PASSWD",
        "GOOGLE_APPLICATION_CREDENTIALS",
    ];
    let kept = [
        "CARGO_TARGET_DIR",
        "EDITOR",
        "KEYBOARD_LAYOUT",
        "SSH_AUTH_SOCK",
    ];
    let environment = credentials
        .iter()
        .chain(&kept)
        .map(|name| (name.to_string(), "value".to_string()))
        .collect::<BTreeMap<_, _>>();

    // Act
    let granted = bash_environment(&environment)
        .into_iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        granted,
        [
            "SSH_AUTH_SOCK",
            "CARGO_TARGET_DIR",
            "EDITOR",
            "KEYBOARD_LAYOUT"
        ]
    );
}

#[test]
/// Withholds the directory provider exchanges are recorded to, which holds
/// prompts and is written outside the sandbox.
fn bash_environment_drops_the_exchange_recording_directory() {
    // Arrange
    let environment = environment(&[
        ("AG_HARNESS_EXCHANGE_DIR", "/var/exchanges"),
        ("AG_HARNESS_OTHER", "kept"),
    ]);

    // Act
    let granted = bash_environment(&environment)
        .into_iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(granted, ["AG_HARNESS_OTHER"]);
}

#[test]
/// Withholds the OpenTelemetry exporter's header variables from commands,
/// whatever their case, and keeps the exporter's other settings.
fn bash_environment_drops_otlp_exporter_headers() {
    // Arrange
    let environment = environment(&[
        ("OTEL_EXPORTER_OTLP_ENDPOINT", "https://collector.example"),
        ("OTEL_EXPORTER_OTLP_HEADERS", "authorization=value"),
        ("OTEL_EXPORTER_OTLP_LOGS_HEADERS", "authorization=value"),
        ("OTEL_EXPORTER_OTLP_METRICS_HEADERS", "authorization=value"),
        ("OTEL_EXPORTER_OTLP_PROTOCOL", "grpc"),
        ("OTEL_EXPORTER_OTLP_TRACES_HEADERS", "authorization=value"),
        ("OTEL_SERVICE_NAME", "service"),
        ("RESPONSE_HEADERS", "kept"),
        ("otel_exporter_otlp_headers", "authorization=value"),
    ]);

    // Act
    let granted = bash_environment(&environment)
        .into_iter()
        .map(|(name, _)| name.as_str())
        .collect::<Vec<_>>();

    // Assert
    assert_eq!(
        granted,
        [
            "OTEL_EXPORTER_OTLP_ENDPOINT",
            "OTEL_EXPORTER_OTLP_PROTOCOL",
            "OTEL_SERVICE_NAME",
            "RESPONSE_HEADERS"
        ]
    );
}

#[test]
/// Grants the sandbox's own `TMPDIR` and tool caches in place of the host's.
fn bash_policies_replace_host_temporary_and_cache_directories() {
    // Arrange
    let sandbox = CommandSandbox::new(
        Path::new("/data-root"),
        PathBuf::from("/data-root/session-1/tmp"),
        &BTreeMap::new(),
    );
    let host = environment(&[
        ("CARGO_HOME", "/home/test/.cargo"),
        ("PATH", "/usr/bin"),
        ("TMPDIR", "/tmp/host"),
        ("XDG_CACHE_HOME", "/home/test/.cache"),
    ]);
    let without_host_values = environment(&[("PATH", "/usr/bin")]);
    let policy = |environment: &BTreeMap<String, String>| {
        RunOptions::new(
            session_schema(),
            PermissionMode::AutoEdit,
            environment,
            &ToolEnvironment::default(),
            &sandbox,
            false,
        )
        .expect("options")
        .bash
    };

    // Act
    let with_host = policy(&host);
    let without_host = policy(&without_host_values);

    // Assert
    assert_eq!(with_host, without_host);
}

#[test]
/// Skips variables beyond the harness grant limit instead of failing.
fn run_options_tolerate_oversized_environments() {
    // Arrange
    let environment = (0..100)
        .map(|index| (format!("VAR_{index:03}"), "value".to_string()))
        .collect::<BTreeMap<_, _>>();
    let sandbox = CommandSandbox::new(
        Path::new("/data-root"),
        PathBuf::from("/data-root/session-1/tmp"),
        &environment,
    );

    // Act
    let edit = RunOptions::new(
        session_schema(),
        PermissionMode::AutoEdit,
        &environment,
        &ToolEnvironment::default(),
        &sandbox,
        false,
    );
    let asking = RunOptions::new(
        session_schema(),
        PermissionMode::AutoEdit,
        &environment,
        &ToolEnvironment::default(),
        &sandbox,
        true,
    );
    let read_only = [PermissionMode::ReadOnly, PermissionMode::ReadOnlyOffline].map(|mode| {
        RunOptions::new(
            session_schema(),
            mode,
            &environment,
            &ToolEnvironment::default(),
            &sandbox,
            true,
        )
    });

    // Assert
    let edit = edit.expect("edit options should build");
    assert!(edit.bash.is_some());
    let asking = asking.expect("asking options should build");
    assert_eq!(
        asking.bash,
        edit.bash.clone().map(BashConfig::with_unsandboxed_requests)
    );
    assert_ne!(asking.bash, edit.bash);
    assert_eq!(
        edit.tools.names().collect::<Vec<_>>(),
        ["read", "write", "bash"]
    );
    // A read-only turn, offline or not, gets no command and so no network.
    for read_only in read_only {
        let read_only = read_only.expect("read-only options should build");
        assert!(read_only.bash.is_none());
        assert_eq!(read_only.tools.names().collect::<Vec<_>>(), ["read"]);
    }
    // A run answered from its prompt alone gets no tool at all.
    let without_tools = RunOptions::without_tools(session_schema());
    assert!(!without_tools.offers_bash());
    assert!(without_tools.tools.is_empty());
}

#[test]
/// Finds the first usable absolute Git and reports invalid worktrees.
fn repository_resolves_git_from_path() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree");
    let real_path = std::env::var("PATH").expect("test PATH should be set");
    let with_decoys = environment(&[(
        "PATH",
        &format!("relative/bin:/nonexistent-agentty-bin:{real_path}"),
    )]);

    // Act
    let found = repository(worktree.path(), &with_decoys);
    let missing_git = repository(worktree.path(), &environment(&[("PATH", "/nonexistent")]));
    let missing_root = repository(
        &PathBuf::from("/nonexistent-agentty-worktree"),
        &environment(&[("PATH", &real_path)]),
    );

    // Assert
    assert!(found.is_ok(), "{found:?}");
    assert_eq!(
        missing_git.err(),
        Some("The harness needs a Git executable on PATH.".to_string())
    );
    assert!(
        missing_root
            .expect_err("missing worktree should fail")
            .starts_with("Invalid harness worktree")
    );
}

#[test]
/// Maps every reasoning level to the matching harness effort.
fn reasoning_levels_map_one_to_one() {
    // Arrange
    let cases = [
        (ReasoningLevel::Low, ReasoningEffort::Low),
        (ReasoningLevel::Medium, ReasoningEffort::Medium),
        (ReasoningLevel::High, ReasoningEffort::High),
        (ReasoningLevel::XHigh, ReasoningEffort::XHigh),
        (ReasoningLevel::Max, ReasoningEffort::Max),
    ];

    // Act / Assert
    for (level, effort) in cases {
        assert_eq!(reasoning_effort(level), effort);
    }
}

#[test]
/// Serves Claude ids shared with the Claude Code backend through the
/// Anthropic provider, under an `anthropic/<model>` key, and without
/// credentials when only resuming.
fn claude_models_register_on_the_anthropic_provider() {
    // Arrange
    let worktree = tempfile::tempdir().expect("worktree");
    let real_path = std::env::var("PATH").expect("test PATH should be set");
    let keyed = environment(&[("ANTHROPIC_API_KEY", "key"), ("PATH", &real_path)]);
    let unkeyed = environment(&[("PATH", &real_path)]);
    let repository = repository(worktree.path(), &unkeyed).expect("repository");
    let context = HarnessContext {
        approval: None,
        compacts: false,
        delegate_model: None,
        sandbox: SESSION_SANDBOX,
        summary_model: None,
        environment: &unkeyed,
        instruction_files: true,
        reasoning_level: ReasoningLevel::Medium,
        repository: &repository,
        running_model: None,
    };

    // Act
    let selection = ModelSelection::resolve("claude-opus-5-5", &keyed).expect("served model");
    let registry = selection.registry(&keyed, None).expect("registry");
    let missing_key = selection.registry(&unkeyed, None);
    let resume_only = selection.resume_only_harness(&context, |_: LifecycleEvent| {});

    // Assert
    assert_eq!(selection.key(), "anthropic/claude-opus-5-5");
    assert_eq!(
        ModelSelection::from_key("anthropic/claude-opus-5-5").as_ref(),
        Some(&selection)
    );
    assert_eq!(ModelSelection::from_key("anthropic/claude-unlisted"), None);
    let registration = registry
        .resolve("anthropic/claude-opus-5-5")
        .expect("registration");
    assert_eq!(registration.identity().revision(), "agentty-native-2");
    assert_eq!(
        registration.capabilities().profile.context_window_tokens(),
        1_000_000
    );
    assert!(registration.capabilities().image_input);
    let error = missing_key.err().expect("a missing key should be reported");
    assert!(
        error.ends_with("Pick the model with `/model` to paste its API key, then retry."),
        "{error}"
    );
    let resume_only = resume_only.expect("resume-only harness");
    let registration = resume_only.model_registration().expect("registration");
    assert_eq!(registration.identity().key(), "anthropic/claude-opus-5-5");
}

#[test]
/// Declares Muse's key, revision, tool calls, and image input.
fn muse_registration_declares_its_identity_and_capabilities() {
    // Arrange
    let environment = environment(&[("MODEL_API_KEY", "key")]);
    let selection = ModelSelection::resolve("muse-spark-1.3", &environment).expect("served model");

    // Act
    let registry = selection.registry(&environment, None).expect("registry");

    // Assert
    let registration = registry
        .resolve("muse/muse-spark-1.3")
        .expect("registration");
    assert_eq!(registration.identity().revision(), "agentty-native-2");
    assert!(registration.capabilities().tool_calls);
    assert!(registration.capabilities().image_input);
}

#[tokio::test]
/// Resumes a session recorded on the hand-built registration of earlier
/// releases, which declared the same `provider/model` key, revision, and
/// capabilities the catalog registration now derives. That registration
/// had no prices, which the current one carries without a new revision.
async fn sessions_recorded_on_manual_registrations_resume_on_catalog_registrations() {
    // Arrange
    let environment = environment(&[("KIMI_API_KEY", "key"), ("KIMI_BASE_URL", "http://kimi")]);
    let selection = ModelSelection::resolve("kimi-k3", &environment).expect("served model");
    let registry = selection.registry(&environment, None).expect("registry");
    let current = registry.resolve("kimi/kimi-k3").expect("registration");
    // Earlier releases declared the provider catalog's profile for Kimi K3.
    let recorded_profile = ModelProvider::Kimi
        .declared_profile("kimi-k3", |_| Err(std::env::VarError::NotPresent))
        .expect("hosted catalog profiles read no environment")
        .expect("Kimi K3 declares a profile");
    let capabilities = ModelCapabilities::new(recorded_profile)
        .with_image_input(true)
        .with_tool_calls(true);
    let mut recorded = ModelRegistry::new();
    recorded
        .register(
            ExecutionIdentity::new("kimi/kimi-k3", "agentty-native-2").expect("identity"),
            ResumeOnlyModel {
                metadata: current.metadata().expect("metadata"),
            },
            capabilities,
        )
        .expect("recorded registration");
    let store: Arc<dyn SessionStore> = Arc::new(MemoryStore::new());
    Harness::from_registry(&recorded, "kimi/kimi-k3")
        .expect("recorded harness")
        .store(Arc::clone(&store))
        .session("recorded", session_schema())
        .create()
        .await
        .expect("recorded session");

    // Act
    let resumed = Harness::from_registry(&registry, &selection.key())
        .expect("harness")
        .store(store)
        .resume("recorded")
        .await;

    // Assert
    assert_eq!(
        current.identity(),
        recorded
            .resolve("kimi/kimi-k3")
            .expect("recorded")
            .identity()
    );
    assert_eq!(current.capabilities(), capabilities);
    assert_eq!(
        current.catalog_spec().and_then(ModelSpec::pricing),
        ModelProvider::Kimi.pricing("kimi-k3")
    );
    assert!(ModelProvider::Kimi.pricing("kimi-k3").is_some());
    resumed.expect("the catalog registration resumes the recorded session");
}

#[tokio::test]
/// Sends every protocol schema to Claude using only the JSON Schema keywords
/// its structured outputs accept, which the API otherwise answers with a
/// `400`.
async fn protocol_schemas_send_only_keywords_claude_accepts() {
    for profile in [
        ProtocolRequestProfile::FocusedReview,
        ProtocolRequestProfile::GraphProposal,
        ProtocolRequestProfile::ReviewMetadata,
        ProtocolRequestProfile::SessionTurn,
        ProtocolRequestProfile::UtilityPrompt,
    ] {
        // Arrange
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/messages"))
            .respond_with(ResponseTemplate::new(400).set_body_json(json!({})))
            .mount(&server)
            .await;
        let client = ModelClient::anthropic(AnthropicConfig {
            api_key: "claude-key".to_string(),
            base_url: format!("{}/v1", server.uri()),
            model: "claude-haiku-5-5".to_string(),
        })
        .expect("client")
        .with_structured_output(StructuredOutputMode::JsonSchema)
        .expect("Claude models take native output");
        let schema = output_schema(profile, None).expect("schema");

        // Act
        let _rejected = client.complete(ModelRequest::new("Answer", schema)).await;

        // Assert
        let requests = server.received_requests().await.expect("recording");
        let body: Value = requests[0].body_json().expect("JSON request body");
        assert_claude_accepts(
            &body["output_config"]["format"]["schema"],
            &format!("{profile:?}"),
        );
    }
}

/// Asserts that `schema`, found at `at`, uses only the keywords, values, and
/// combinator shapes Anthropic documents as supported for structured
/// outputs: an `anyOf` only beside annotations, and no `allOf` of two or
/// more schemas where one directly holds `$ref`, `anyOf`, or `allOf`.
fn assert_claude_accepts(schema: &Value, at: &str) {
    const ANY_OF_SIBLINGS: [&str; 6] = [
        "$defs",
        "anyOf",
        "default",
        "definitions",
        "description",
        "title",
    ];
    const FORMATS: [&str; 10] = [
        "date",
        "date-time",
        "duration",
        "email",
        "hostname",
        "ipv4",
        "ipv6",
        "time",
        "uri",
        "uuid",
    ];
    let Some(object) = schema.as_object() else {
        return;
    };
    if object.contains_key("anyOf") {
        let siblings: Vec<_> = object
            .keys()
            .filter(|keyword| !ANY_OF_SIBLINGS.contains(&keyword.as_str()))
            .collect();
        assert!(siblings.is_empty(), "{at}: `anyOf` beside {siblings:?}");
    }
    if let Some(branches) = object
        .get("allOf")
        .and_then(Value::as_array)
        .filter(|branches| branches.len() > 1)
    {
        assert!(
            branches.iter().all(|branch| ["$ref", "anyOf", "allOf"]
                .iter()
                .all(|keyword| branch.get(keyword).is_none())),
            "{at}: `allOf` of several schemas holds `$ref`, `anyOf`, or `allOf`"
        );
    }
    for (keyword, value) in object {
        let at = format!("{at}/{keyword}");
        match keyword.as_str() {
            "$defs" | "definitions" | "properties" => {
                for (name, nested) in value.as_object().expect("schema map") {
                    assert_claude_accepts(nested, &format!("{at}/{name}"));
                }
            }
            "allOf" | "anyOf" => {
                for (index, nested) in value.as_array().expect("schema list").iter().enumerate() {
                    assert_claude_accepts(nested, &format!("{at}/{index}"));
                }
            }
            "items" => assert_claude_accepts(value, &at),
            "additionalProperties" => assert_eq!(value, &json!(false), "{at}"),
            "format" => assert!(
                value
                    .as_str()
                    .is_some_and(|format| FORMATS.contains(&format)),
                "{at}: {value}"
            ),
            "minItems" => assert!(value.as_u64().is_some_and(|items| items <= 1), "{at}"),
            other => assert!(
                [
                    "$ref",
                    "const",
                    "default",
                    "description",
                    "enum",
                    "pattern",
                    "required",
                    "title",
                    "type"
                ]
                .contains(&other),
                "Claude structured outputs reject `{at}`"
            ),
        }
    }
}

struct DuplicateTestToolHandler;

#[async_trait::async_trait]
impl ag_harness::tool::ToolHandler for DuplicateTestToolHandler {
    fn definition(&self) -> ag_harness::tool::ToolDefinition {
        ag_harness::tool::ToolDefinition::new(
            "read_file",
            "Duplicate tool name",
            json!({ "type": "object" }),
        )
        .expect("definition")
    }

    fn effects(&self) -> ag_harness::tool::ToolEffects {
        ag_harness::tool::ToolEffects::ReadOnly
    }

    async fn call(
        &self,
        _arguments: Value,
        _context: ag_harness::tool::ToolContext,
    ) -> Result<ag_harness::tool::ToolOutput, ag_harness::tool::ToolError> {
        Ok(ag_harness::tool::ToolOutput::new("unused"))
    }
}

#[test]
fn run_options_extend_tools_preserves_empty_and_rejects_duplicate_tool_name() {
    // Arrange
    let environment = BTreeMap::from([("PATH".to_string(), "/usr/bin".to_string())]);
    let sandbox = CommandSandbox::new(
        Path::new("/data-root"),
        PathBuf::from("/data-root/session-1/tmp"),
        &environment,
    );
    let options = RunOptions::new(
        session_schema(),
        PermissionMode::AutoEdit,
        &environment,
        &ToolEnvironment::default(),
        &sandbox,
        false,
    )
    .expect("options");

    // Act
    let unchanged = options
        .extend_tools(Vec::new())
        .expect("empty extension succeeds");
    let duplicate = unchanged.extend_tools(vec![
        Arc::new(DuplicateTestToolHandler),
        Arc::new(DuplicateTestToolHandler),
    ]);

    // Assert
    assert!(matches!(
        duplicate,
        Err(message) if message.contains("Failed to register MCP tool handlers:")
    ));
}
