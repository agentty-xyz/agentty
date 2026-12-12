//! Agent model parsing, provider support, metadata, and served-model tests.

use crate::agent::{AgentKind, AgentModel, AgentSelection, AgentSelectionMetadata, ServedModel};

#[test]
/// Ensures model parsing is constrained to the selected provider.
fn test_parse_model_returns_none_for_models_from_other_providers() {
    // Arrange
    let claude_kind = AgentKind::Claude;
    let antigravity_model = AgentModel::Gemini38Flash.as_str();

    // Act
    let parsed_model = claude_kind.parse_model(antigravity_model);

    // Assert
    assert_eq!(parsed_model, None);
}

#[test]
/// Ensures current GPT Codex model ids parse as Codex models.
fn test_parse_model_parses_current_codex_models() {
    // Arrange
    let codex_kind = AgentKind::Codex;

    // Act
    let parsed_astra = codex_kind.parse_model("gpt-6-astra");
    let parsed_gpt_61_sol = codex_kind.parse_model("gpt-6.1-sol");
    let parsed_gpt_6_luna = codex_kind.parse_model("gpt-6-luna");
    let parsed_terra = codex_kind.parse_model("gpt-5.6-terra");
    let parsed_spark = codex_kind.parse_model("gpt-5.3-codex-spark");
    let gpt_61_sol_description = AgentModel::Gpt61Sol.description();
    let gpt_6_luna_description = AgentModel::Gpt6Luna.description();

    // Assert
    assert_eq!(parsed_astra, Some(AgentModel::Gpt6Astra));
    assert_eq!(parsed_gpt_61_sol, Some(AgentModel::Gpt61Sol));
    assert_eq!(parsed_gpt_6_luna, Some(AgentModel::Gpt6Luna));
    assert_eq!(parsed_terra, Some(AgentModel::Gpt56Terra));
    assert_eq!(parsed_spark, Some(AgentModel::Gpt53CodexSpark));
    assert_eq!(
        gpt_61_sol_description,
        "Near-Astra Codex model for complex work at a lower cost."
    );
    assert_eq!(
        gpt_6_luna_description,
        "Efficient Codex model for focused, high-volume tasks."
    );
}

#[test]
/// Ensures Antigravity parses current raw Gemini model ids as its model
/// selections and rejects retired ones.
fn test_parse_model_parses_antigravity() {
    // Arrange
    let antigravity_kind = AgentKind::Antigravity;

    // Act
    let parsed_argon = antigravity_kind.parse_model("gemini-4-argon");
    let parsed_flash_38 = antigravity_kind.parse_model("gemini-3.8-flash");
    let parsed_retired_pro = antigravity_kind.parse_model("gemini-3.1-pro-preview");
    let parsed_retired_flash_lite = antigravity_kind.parse_model("gemini-3.5-flash-lite");

    // Assert
    assert_eq!(parsed_argon, Some(AgentModel::Gemini4Argon));
    assert_eq!(parsed_flash_38, Some(AgentModel::Gemini38Flash));
    assert_eq!(parsed_retired_pro, None);
    assert_eq!(parsed_retired_flash_lite, None);
}

#[test]
/// Ensures Antigravity rejects the invalid non-preview Gemini 3.1 Pro
/// identifier.
fn test_parse_model_rejects_non_preview_gemini_31_pro() {
    // Arrange
    let antigravity_kind = AgentKind::Antigravity;

    // Act
    let parsed_model = antigravity_kind.parse_model("gemini-3.1-pro");

    // Assert
    assert_eq!(parsed_model, None);
}

#[test]
/// Ensures the retired `gemini` provider name loads as Antigravity, which
/// serves the same models, while CLI-backed providers exclude it.
fn test_retired_gemini_provider_name_parses_as_antigravity() {
    // Arrange
    let names = ["gemini", "Gemini", "antigravity", "agy"];

    // Act
    let parsed_kinds = names.map(|name| name.parse::<AgentKind>().ok());

    // Assert
    assert_eq!(parsed_kinds, [Some(AgentKind::Antigravity); 4]);
    assert_eq!(
        AgentKind::ALL,
        &[AgentKind::Antigravity, AgentKind::Claude, AgentKind::Codex]
    );
    assert_eq!(AgentKind::Antigravity.name(), "antigravity");
}

#[test]
/// Ensures current Gemini models expose their user-facing descriptions.
fn test_current_gemini_models_have_current_descriptions() {
    // Arrange
    let models = [
        AgentModel::Gemini4Neon,
        AgentModel::Gemini4Argon,
        AgentModel::Gemini4Hydrogen,
        AgentModel::GeminiProOrchestrator,
        AgentModel::Gemini38Flash,
    ];

    // Act
    let descriptions = models.map(|model| model.description());

    // Assert
    assert_eq!(
        descriptions,
        [
            "Gemini 4 Neon model with extra-high reasoning effort.",
            "Gemini 4 Argon model.",
            "Gemini 4 Hydrogen model with extra-high reasoning effort.",
            "Orchestrator (Argon) model that coordinates subagents.",
            "Fast Gemini model for agentic and multimodal tasks.",
        ]
    );
}

#[test]
/// Ensures retired GPT model ids no longer parse as selectable models.
fn test_parse_model_rejects_retired_gpt_models() {
    // Arrange
    let codex_kind = AgentKind::Codex;

    // Act
    let parsed_gpt_54 = codex_kind.parse_model("gpt-5.4");
    let parsed_gpt_54_mini = codex_kind.parse_model("gpt-5.4-mini");

    // Assert
    assert_eq!(parsed_gpt_54, None);
    assert_eq!(parsed_gpt_54_mini, None);
}

#[test]
/// Ensures retired Claude aliases no longer parse as selectable
/// models.
fn test_parse_model_rejects_retired_claude_aliases() {
    // Arrange
    let claude_kind = AgentKind::Claude;

    // Act
    let parsed_opus_46 = claude_kind.parse_model("claude-opus-4-6");
    let parsed_opus_47 = claude_kind.parse_model("claude-opus-4-7");
    let parsed_sonnet_46 = claude_kind.parse_model("claude-sonnet-4-6");
    let parsed_sonnet_5 = claude_kind.parse_model("claude-sonnet-5");

    // Assert
    assert_eq!(parsed_opus_46, None);
    assert_eq!(parsed_opus_47, None);
    assert_eq!(parsed_sonnet_46, None);
    assert_eq!(parsed_sonnet_5, None);
}

#[test]
/// Ensures current Claude model ids parse as supported Claude models.
fn test_parse_model_parses_current_claude_models() {
    // Arrange
    let claude_kind = AgentKind::Claude;

    // Act
    let parsed_opus_55 = claude_kind.parse_model("claude-opus-5-5");
    let parsed_sonnet_55 = claude_kind.parse_model("claude-sonnet-5-5");
    let parsed_fable_52 = claude_kind.parse_model("claude-fable-5-2");
    let parsed_haiku_55 = claude_kind.parse_model("claude-haiku-5-5");

    // Assert
    assert_eq!(parsed_opus_55, Some(AgentModel::ClaudeOpus55));
    assert_eq!(parsed_sonnet_55, Some(AgentModel::ClaudeSonnet55));
    assert_eq!(parsed_fable_52, Some(AgentModel::ClaudeFable52));
    assert_eq!(AgentModel::ClaudeFable52.as_str(), "claude-fable-5-2");
    assert_eq!(
        AgentModel::ClaudeFable52.description(),
        "Claude Fable model for creative, narrative-heavy tasks."
    );
    assert_eq!(parsed_haiku_55, Some(AgentModel::ClaudeHaiku55));
    assert_eq!(AgentModel::ClaudeOpus55.as_str(), "claude-opus-5-5");
    assert_eq!(
        AgentModel::ClaudeOpus55.description(),
        "Latest Claude Opus model for complex agentic tasks."
    );
}

#[test]
/// Ensures Codex models are supported by Codex only.
fn test_codex_models_are_supported_by_codex() {
    // Arrange
    let models = [
        AgentModel::Gpt62Sol,
        AgentModel::Gpt62Astra,
        AgentModel::Gpt6Astra,
        AgentModel::Gpt61Sol,
        AgentModel::Gpt6Luna,
        AgentModel::Gpt56Terra,
        AgentModel::Gpt53CodexSpark,
    ];

    // Act
    let supported = models.map(|model| AgentKind::Codex.supports_model(model));
    let unsupported = models.map(|model| AgentKind::Claude.supports_model(model));

    // Assert
    assert_eq!(supported, [true; 7]);
    assert_eq!(unsupported, [false; 7]);
    assert_eq!(AgentModel::Gpt62Astra.owner_kind(), AgentKind::Codex);
    assert!(AgentSelection::new(AgentKind::Codex, AgentModel::Gpt62Astra).supports_fast_mode());
}

#[test]
/// Ensures Claude models are owned by Claude and only Opus and Sonnet are
/// shared with Antigravity.
fn test_claude_models_are_supported_by_claude() {
    // Arrange
    let models = [
        AgentModel::ClaudeOpus55,
        AgentModel::ClaudeSonnet55,
        AgentModel::ClaudeFable52,
        AgentModel::ClaudeHaiku55,
    ];

    // Act
    let supported = models.map(|model| AgentKind::Claude.supports_model(model));
    let owners = models.map(AgentModel::owner_kind);
    let codex_supported = models.map(|model| AgentKind::Codex.supports_model(model));
    let antigravity_supported = models.map(|model| AgentKind::Antigravity.supports_model(model));

    // Assert
    assert_eq!(supported, [true; 4]);
    assert_eq!(owners, [AgentKind::Claude; 4]);
    assert_eq!(codex_supported, [false; 4]);
    assert_eq!(antigravity_supported, [true, true, false, false]);
}

#[test]
/// Ensures Antigravity-owned models stay owned by Antigravity and only
/// Gemini 4 Neon, which the Gemini API also serves, runs on the harness.
fn test_gemini_models_are_supported_by_antigravity() {
    // Arrange
    let models = [
        AgentModel::Gemini4Neon,
        AgentModel::Gemini4Argon,
        AgentModel::Gemini4Hydrogen,
        AgentModel::GeminiProOrchestrator,
        AgentModel::Gemini38Flash,
        AgentModel::GptOss120b,
    ];

    // Act
    let antigravity_supported = models.map(|model| AgentKind::Antigravity.supports_model(model));
    let owners = models.map(AgentModel::owner_kind);
    let codex_supported = models.map(|model| AgentKind::Codex.supports_model(model));
    let harness_supported = models.map(|model| AgentKind::Harness.supports_model(model));

    // Assert
    assert_eq!(AgentKind::Antigravity.declared_models(), models);
    assert_eq!(antigravity_supported, [true; 6]);
    assert_eq!(owners, [AgentKind::Antigravity; 6]);
    assert_eq!(codex_supported, [false; 6]);
    assert_eq!(harness_supported, [true, false, false, false, false, false]);
}

#[test]
/// Ensures only providers with a response-speed control report support.
fn test_supports_speed_mode_covers_claude_and_codex_only() {
    // Arrange
    let kinds = [AgentKind::Claude, AgentKind::Codex, AgentKind::Antigravity];

    // Act
    let supported = kinds.map(AgentKind::supports_speed_mode);

    // Assert
    assert_eq!(supported, [true, true, false]);
}

#[test]
/// Ensures Antigravity model selections pass raw Gemini ids to provider
/// transports.
fn test_antigravity_provider_model_str_returns_raw_gemini_model() {
    // Arrange
    let model = AgentModel::Gemini38Flash;

    // Act
    let persisted_model = model.as_str();
    let provider_model = model.provider_model_str();

    // Assert
    assert_eq!(persisted_model, "gemini-3.8-flash");
    assert_eq!(provider_model, "gemini-3.8-flash");
}

#[test]
fn test_model_strings_respect_provider_ownership() {
    // Arrange
    let model = AgentModel::ClaudeOpus55;

    // Act / Assert
    assert_eq!(
        AgentKind::Claude.parse_model("claude-opus-5-5"),
        Some(model)
    );
    assert_eq!(AgentKind::Codex.parse_model("claude-opus-5-5"), None);
    assert!("custom-harness".parse::<AgentKind>().is_err());
}

#[test]
fn test_reasoning_metadata_matches_runtime_preferences() {
    // Arrange
    let level = ag_contracts::ReasoningLevel::High;

    // Act / Assert
    assert_eq!(AgentSelectionMetadata::name(&level), level.as_str());
    assert_eq!(
        AgentSelectionMetadata::description(&level),
        level.description()
    );
}

#[test]
/// Ensures the harness has its own identity and default model but no CLI
/// executable or speed control.
fn test_harness_kind_metadata() {
    // Arrange
    let harness_kind = AgentKind::Harness;

    // Act
    let parsed_kind = "harness".parse::<AgentKind>();

    // Assert
    assert_eq!(parsed_kind, Ok(AgentKind::Harness));
    assert_eq!(harness_kind.to_string(), "harness");
    assert_eq!(
        AgentSelectionMetadata::description(&harness_kind),
        "Native Agentty harness agent."
    );
    assert_eq!(harness_kind.executable_name(), None);
    assert_eq!(AgentKind::Codex.executable_name(), Some("codex"));
    assert_eq!(harness_kind.default_model(), AgentModel::MuseSpark13);
    assert!(!harness_kind.supports_speed_mode());
    assert!(!AgentKind::ALL.contains(&harness_kind));
}

#[test]
/// Ensures every CLI-backed provider exposes its executable and selector
/// metadata.
fn test_cli_kind_metadata() {
    // Arrange
    let kinds = [AgentKind::Antigravity, AgentKind::Claude, AgentKind::Codex];

    // Act
    let metadata = kinds.map(|kind| {
        (
            kind.executable_name(),
            AgentSelectionMetadata::name(&kind),
            AgentSelectionMetadata::description(&kind),
        )
    });

    // Assert
    assert_eq!(
        metadata,
        [
            (Some("agy"), "antigravity", "Google Antigravity CLI agent."),
            (Some("claude"), "claude", "Anthropic Claude Code agent."),
            (Some("codex"), "codex", "OpenAI Codex CLI agent."),
        ]
    );
}

#[test]
/// Ensures a selection never pairs a provider with another provider's model.
fn test_agent_selection_falls_back_to_the_provider_default_model() {
    // Arrange
    let kind = AgentKind::Claude;

    // Act
    let selection = AgentSelection::new(kind, AgentModel::Gpt61Sol);

    // Assert
    assert_eq!(selection.kind, kind);
    assert_eq!(selection.model, kind.default_model());
}

#[test]
/// Ensures the harness lists every model of its own catalog block and shares
/// the Codex models the Responses API serves, without Codex Spark, the
/// Claude models the Anthropic Messages API serves, which stay owned by the
/// Claude backend, and Gemini 4 Neon, which stays owned by Antigravity.
fn test_harness_models_include_its_own_and_shared_codex_and_claude_models() {
    // Arrange
    let harness_models = AgentKind::Harness.models();

    // Act
    let declared = AgentKind::Harness.declared_models();

    // Assert
    assert!(declared.iter().all(|model| harness_models.contains(model)));
    assert!(AgentKind::Harness.supports_model(AgentModel::Gpt61Sol));
    assert!(AgentKind::Codex.supports_model(AgentModel::Gpt61Sol));
    assert!(!AgentKind::Harness.supports_model(AgentModel::Gpt53CodexSpark));
    assert!(AgentKind::Harness.supports_model(AgentModel::ChatGptGpt61Sol));
    assert!(!AgentKind::Codex.supports_model(AgentModel::ChatGptGpt61Sol));
    for model in AgentKind::Claude.models() {
        assert!(AgentKind::Harness.supports_model(*model), "{model:?}");
        assert_eq!(model.owner_kind(), AgentKind::Claude, "{model:?}");
    }
    let late_providers = [
        AgentModel::DeepSeekV4Pro,
        AgentModel::DeepSeekFlash,
        AgentModel::Glm53,
        AgentModel::Glm53Flash,
        AgentModel::MiniMaxM31Flash,
        AgentModel::Hy4Flash,
        AgentModel::Gemini4Neon,
        AgentModel::Gemini4Carbon,
    ];
    assert_eq!(
        harness_models[harness_models.len() - late_providers.len() - 1],
        AgentModel::ClaudeHaiku55
    );
    assert_eq!(
        &harness_models[harness_models.len() - late_providers.len()..],
        late_providers,
        "only the DeepSeek, GLM, MiniMax, Tencent, and Gemini models follow the Claude models"
    );
    for model in late_providers {
        assert!(!AgentKind::Codex.supports_model(model), "{model:?}");
        assert!(!AgentKind::Claude.supports_model(model), "{model:?}");
    }
    for model in &late_providers[..late_providers.len() - 2] {
        assert_eq!(model.owner_kind(), AgentKind::Harness, "{model:?}");
        assert!(!AgentKind::Antigravity.supports_model(*model), "{model:?}");
    }
    // The harness shares Antigravity's Gemini 4 Neon under its one id and
    // owns Gemini 4 Carbon, which Antigravity does not serve.
    assert_eq!(AgentModel::Gemini4Neon.owner_kind(), AgentKind::Antigravity);
    assert!(AgentKind::Antigravity.supports_model(AgentModel::Gemini4Neon));
    assert_eq!(AgentModel::Gemini4Carbon.owner_kind(), AgentKind::Harness);
    assert!(!AgentKind::Antigravity.supports_model(AgentModel::Gemini4Carbon));
    assert_eq!(
        AgentModel::ALL
            .iter()
            .filter(|model| model.as_str() == "gemini-4-neon")
            .count(),
        1
    );
    assert_eq!(
        AgentModel::DeepSeekV4Pro.description(),
        "DeepSeek V4 Pro, DeepSeek's most capable model."
    );
    assert_eq!(
        AgentModel::DeepSeekFlash.description(),
        "DeepSeek V4.1 Flash, a fast and cheap DeepSeek model."
    );
    assert_eq!(
        [
            AgentModel::Glm53,
            AgentModel::Glm53Flash,
            AgentModel::MiniMaxM31Flash,
            AgentModel::Hy4Flash,
            AgentModel::Gemini4Carbon,
        ]
        .map(|model| model.description()),
        [
            "GLM 5.3, Z.ai's most capable model.",
            "GLM 5.3 Flash, a fast and cheap Z.ai model.",
            "MiniMax M3.1 Flash, a fast and cheap MiniMax model.",
            "Hy4 flash, a fast and cheap Tencent model.",
            "Gemini 4 Carbon model served through the Gemini API.",
        ]
    );
    assert_eq!(
        AgentModel::OpenAiCompatible(ServedModel::CONFIGURED).owner_kind(),
        AgentKind::Harness
    );
}

#[test]
/// Ensures served model ids round-trip and only Harness runs them.
fn test_served_model_ids_parse_for_harness_only() {
    // Arrange
    let served = ServedModel::new(" qwen3:latest ").expect("nonblank served name");

    // Act
    let parsed = AgentKind::Harness.parse_model("openai-compatible/qwen3:latest");
    let configured = AgentKind::Harness.parse_model("openai-compatible");
    let parsed_by_claude = AgentKind::Claude.parse_model("openai-compatible/qwen3:latest");

    // Assert
    assert_eq!(parsed, Some(AgentModel::OpenAiCompatible(served)));
    assert_eq!(served.id(), "openai-compatible/qwen3:latest");
    assert_eq!(served.name(), Some("qwen3:latest"));
    assert_eq!(AgentModel::OpenAiCompatible(served).name(), "qwen3:latest");
    assert_eq!(
        AgentModel::OpenAiCompatible(served).as_str(),
        "openai-compatible/qwen3:latest"
    );
    assert_eq!(
        configured,
        Some(AgentModel::OpenAiCompatible(ServedModel::CONFIGURED))
    );
    assert_eq!(ServedModel::CONFIGURED.name(), None);
    assert_eq!(
        AgentModel::OpenAiCompatible(ServedModel::CONFIGURED).name(),
        "openai-compatible"
    );
    assert_eq!(parsed_by_claude, None);
    assert_eq!(
        AgentModel::OpenAiCompatible(served).description(),
        "Model served by a local or self-hosted OpenAI-compatible server, such as Ollama."
    );
}

#[test]
/// Ensures short names compact verbose ids and default to the menu name.
fn test_short_name_compacts_verbose_ids_and_defaults_to_menu_name() {
    // Arrange
    let served = ServedModel::new("qwen3:latest").expect("nonblank served name");
    let expected_short_names = [
        (AgentModel::ClaudeOpus55, "opus-5.5"),
        (AgentModel::ClaudeSonnet55, "sonnet-5.5"),
        (AgentModel::ClaudeHaiku55, "haiku-5.5"),
        (AgentModel::ClaudeFable52, "fable-5.2"),
        (AgentModel::Gemini4Argon, "gemini-4-argon"),
        (AgentModel::Gpt61Sol, "gpt-6.1-sol"),
        (AgentModel::OpenAiCompatible(served), "qwen3:latest"),
        (
            AgentModel::OpenAiCompatible(ServedModel::CONFIGURED),
            "openai-compatible",
        ),
    ];

    // Act
    let short_names = expected_short_names.map(|(model, _)| (model, model.short_name()));

    // Assert
    assert_eq!(short_names, expected_short_names);
    assert_eq!(AgentModel::ClaudeOpus55.as_str(), "claude-opus-5-5");
}

#[test]
/// Ensures blank or foreign served model ids are rejected.
fn test_served_model_rejects_blank_and_foreign_ids() {
    // Arrange, Act, Assert
    assert_eq!(ServedModel::new("  "), None);
    assert!("openai-compatible/ ".parse::<AgentModel>().is_err());
    assert!("openai-compatiblex".parse::<AgentModel>().is_err());
    assert!("openai-compatiblex/qwen3".parse::<AgentModel>().is_err());
}

#[test]
/// Ensures equal served names intern to one shared id.
fn test_served_model_interns_equal_names_once() {
    // Arrange, Act
    let first = ServedModel::new("llama3.2:3b").expect("served name");
    let second = ServedModel::new("llama3.2:3b").expect("served name");

    // Assert
    assert_eq!(first, second);
    assert!(std::ptr::eq(first.id(), second.id()));
}
