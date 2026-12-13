//! Persisted agent model parsing tests, including retired and legacy values.

use crate::agent::{
    AgentKind, AgentModel, AgentSelection, parse_persisted_session_agent_model,
    resolve_agent_kind_for_model,
};

#[test]
/// Ensures the retirement registry maps retired ids to replacements and
/// leaves current ids unmapped.
fn test_retired_replacement_maps_only_retired_ids() {
    // Arrange
    let retired_ids = [
        ("gemini-3-pro-preview", AgentModel::Gemini4Argon),
        ("gemini-3.1-pro", AgentModel::Gemini4Argon),
        ("gemini-3.1-pro-preview", AgentModel::Gemini4Argon),
        ("gemini-3-flash-preview", AgentModel::Gemini38Flash),
        ("gemini-3.7-flash", AgentModel::Gemini38Flash),
        ("gemini-3.6-flash", AgentModel::Gemini38Flash),
        ("gemini-3.5-flash", AgentModel::Gemini38Flash),
        ("gemini-3.5-flash-lite", AgentModel::Gemini38Flash),
        ("gemini-3.1-flash-lite-preview", AgentModel::Gemini38Flash),
        ("claude-fable-5", AgentModel::ClaudeFable52),
        ("claude-fable-5-1", AgentModel::ClaudeFable52),
        ("claude-opus-5", AgentModel::ClaudeOpus55),
        ("claude-haiku-4-5-20251001", AgentModel::ClaudeHaiku55),
        ("gpt-6-sol", AgentModel::Gpt61Sol),
        ("gpt-5.6-sol", AgentModel::Gpt61Sol),
        ("gpt-5.6-terra", AgentModel::Gpt61Sol),
        ("gpt-5.6-luna", AgentModel::Gpt6Luna),
        ("chatgpt/gpt-5.6-sol", AgentModel::ChatGptGpt61Sol),
        ("chatgpt/gpt-5.6-terra", AgentModel::ChatGptGpt61Terra),
        ("chatgpt/gpt-5.6-luna", AgentModel::ChatGptGpt6Luna),
        ("kimi-k2.6", AgentModel::KimiK3),
        ("claude-opus-4-8", AgentModel::ClaudeOpus55),
        ("claude-opus-4-6", AgentModel::ClaudeOpus55),
        ("claude-opus-4-7", AgentModel::ClaudeOpus55),
        ("claude-sonnet-4-6", AgentModel::ClaudeSonnet55),
        ("claude-sonnet-5", AgentModel::ClaudeSonnet55),
        ("gpt-5.5", AgentModel::Gpt61Sol),
        ("gpt-5.4-mini", AgentModel::Gpt6Luna),
        ("gpt-5.4", AgentModel::Gpt61Sol),
        ("gpt-5.3-codex", AgentModel::Gpt61Sol),
        ("gpt-5.2-codex", AgentModel::Gpt53CodexSpark),
    ];

    // Act
    let replacements =
        retired_ids.map(|(retired_id, _)| AgentModel::retired_replacement(retired_id));
    let persisted_parses = retired_ids.map(|(id, _)| AgentModel::parse_persisted(id));
    let selectable_parses = retired_ids.map(|(retired_id, _)| retired_id.parse::<AgentModel>());
    let current_replacements = [
        "gemini-4-argon",
        "gemini-3.8-flash",
        "claude-fable-5-2",
        "claude-opus-5-5",
        "claude-sonnet-5-5",
        "claude-haiku-5-5",
        "gpt-6.1-sol",
    ]
    .map(AgentModel::retired_replacement);
    let unknown_replacement = AgentModel::retired_replacement("not-a-model");

    // Assert
    assert_eq!(
        replacements,
        retired_ids.map(|(_, replacement)| Some(replacement))
    );
    assert_eq!(persisted_parses, retired_ids.map(|(_, model)| Ok(model)));
    assert!(selectable_parses.iter().all(Result::is_err));
    assert_eq!(current_replacements, [None; 7]);
    assert_eq!(unknown_replacement, None);
}

#[test]
/// Ensures persisted model ids parse or migrate to supported
/// models.
fn test_parse_persisted_handles_supported_and_retired_models() {
    // Arrange

    // Act
    let parsed_opus_46 = AgentModel::parse_persisted("claude-opus-4-6");
    let parsed_opus_47 = AgentModel::parse_persisted("claude-opus-4-7");
    let parsed_sonnet_46 = AgentModel::parse_persisted("claude-sonnet-4-6");
    let parsed_sonnet_5 = AgentModel::parse_persisted("claude-sonnet-5");
    let parsed_sonnet_55 = AgentModel::parse_persisted("claude-sonnet-5-5");
    let parsed_gpt_54_mini = AgentModel::parse_persisted("gpt-5.4-mini");
    let parsed_gpt_54 = AgentModel::parse_persisted("gpt-5.4");
    let parsed_gemini_38_flash = AgentModel::parse_persisted("gemini-3.8-flash");
    let parsed_gemini_37_flash = AgentModel::parse_persisted("gemini-3.7-flash");
    let parsed_gemini_36_flash = AgentModel::parse_persisted("gemini-3.6-flash");
    let parsed_gemini_35_flash = AgentModel::parse_persisted("gemini-3.5-flash");
    let parsed_gemini_3_flash_preview = AgentModel::parse_persisted("gemini-3-flash-preview");
    let parsed_gemini_35_flash_lite = AgentModel::parse_persisted("gemini-3.5-flash-lite");
    let parsed_gemini_31_pro = AgentModel::parse_persisted("gemini-3.1-pro");
    let parsed_gemini_31_pro_preview = AgentModel::parse_persisted("gemini-3.1-pro-preview");
    let parsed_gemini_31_flash_lite_preview =
        AgentModel::parse_persisted("gemini-3.1-flash-lite-preview");

    // Assert
    assert_eq!(parsed_opus_46, Ok(AgentModel::ClaudeOpus55));
    assert_eq!(parsed_opus_47, Ok(AgentModel::ClaudeOpus55));
    assert_eq!(parsed_sonnet_46, Ok(AgentModel::ClaudeSonnet55));
    assert_eq!(parsed_sonnet_5, Ok(AgentModel::ClaudeSonnet55));
    assert_eq!(parsed_sonnet_55, Ok(AgentModel::ClaudeSonnet55));
    assert_eq!(parsed_gpt_54_mini, Ok(AgentModel::Gpt6Luna));
    assert_eq!(parsed_gpt_54, Ok(AgentModel::Gpt61Sol));
    assert_eq!(parsed_gemini_38_flash, Ok(AgentModel::Gemini38Flash));
    assert_eq!(parsed_gemini_37_flash, Ok(AgentModel::Gemini38Flash));
    assert_eq!(parsed_gemini_36_flash, Ok(AgentModel::Gemini38Flash));
    assert_eq!(parsed_gemini_35_flash, Ok(AgentModel::Gemini38Flash));
    assert_eq!(parsed_gemini_3_flash_preview, Ok(AgentModel::Gemini38Flash));
    assert_eq!(parsed_gemini_35_flash_lite, Ok(AgentModel::Gemini38Flash));
    assert_eq!(parsed_gemini_31_pro, Ok(AgentModel::Gemini4Argon));
    assert_eq!(parsed_gemini_31_pro_preview, Ok(AgentModel::Gemini4Argon));
    assert_eq!(
        parsed_gemini_31_flash_lite_preview,
        Ok(AgentModel::Gemini38Flash)
    );
}

#[test]
/// Ensures persisted session agent values constrain model parsing instead
/// of deriving provider ownership from the model string.
fn test_parse_persisted_session_agent_model_prefers_saved_agent() {
    // Arrange

    // Act
    let selection = parse_persisted_session_agent_model(Some("codex"), "gemini-3.8-flash");

    // Assert
    assert_eq!(selection.kind(), AgentKind::Codex);
    assert_eq!(selection.model(), AgentKind::Codex.default_model());
}

#[test]
/// Ensures sessions saved on retired harness and Codex models keep their
/// provider and load on the replacement model.
fn test_parse_persisted_session_agent_model_replaces_retired_saved_models() {
    // Arrange
    let saved = [
        (
            "harness",
            "kimi-k2.6",
            AgentKind::Harness,
            AgentModel::KimiK3,
        ),
        (
            "harness",
            "chatgpt/gpt-5.6-terra",
            AgentKind::Harness,
            AgentModel::ChatGptGpt61Terra,
        ),
        (
            "harness",
            "gpt-5.6-terra",
            AgentKind::Harness,
            AgentModel::Gpt61Sol,
        ),
        (
            "codex",
            "gpt-5.6-terra",
            AgentKind::Codex,
            AgentModel::Gpt61Sol,
        ),
    ];

    // Act
    let selections =
        saved.map(|(agent, model, _, _)| parse_persisted_session_agent_model(Some(agent), model));

    // Assert
    assert_eq!(
        selections,
        saved.map(|(_, _, kind, model)| AgentSelection::new(kind, model))
    );
}

#[test]
/// Ensures Antigravity-persisted sessions keep Antigravity ownership for
/// raw Gemini model ids.
fn test_parse_persisted_session_agent_model_preserves_antigravity_models() {
    // Arrange

    // Act
    let selection = parse_persisted_session_agent_model(Some("antigravity"), "gemini-3.8-flash");

    // Assert
    assert_eq!(selection.kind(), AgentKind::Antigravity);
    assert_eq!(selection.model(), AgentModel::Gemini38Flash);
}

#[test]
/// Ensures retired Gemini models resolve to supported
/// Antigravity models, including rows saved by the retired Gemini backend.
fn test_parse_persisted_session_agent_model_resolves_saved_google_models() {
    // Arrange
    let persisted_selections = [
        ("gemini", "gemini-3.5-flash-lite"),
        ("gemini", "gemini-3.5-flash"),
        ("antigravity", "gemini-3.5-flash-lite"),
        ("antigravity", "gemini-3.5-flash"),
    ];

    // Act
    let migrated_selections = persisted_selections.map(|(agent_value, model_value)| {
        parse_persisted_session_agent_model(Some(agent_value), model_value)
    });

    // Assert
    assert_eq!(
        migrated_selections,
        [
            AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
            AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
            AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
            AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash),
        ]
    );
}

#[test]
/// Ensures older persisted rows without `agent` still load through the
/// legacy model-derived compatibility path.
fn test_parse_persisted_session_agent_model_supports_legacy_rows() {
    // Arrange

    // Act
    let selection = parse_persisted_session_agent_model(None, "claude-opus-4-6");

    // Assert
    assert_eq!(selection.kind(), AgentKind::Claude);
    assert_eq!(selection.model(), AgentModel::ClaudeOpus55);
}

#[test]
/// Ensures older `gemini-*` rows without `agent` load as Antigravity.
fn test_parse_persisted_session_agent_model_defaults_legacy_gemini_to_antigravity() {
    // Arrange

    // Act
    let selection = parse_persisted_session_agent_model(None, "gemini-3.8-flash");

    // Assert
    assert_eq!(selection.kind(), AgentKind::Antigravity);
    assert_eq!(selection.model(), AgentModel::Gemini38Flash);
}

#[test]
/// Ensures retired Gemini models in rows without a saved
/// provider resolve through the legacy Antigravity compatibility path.
fn test_parse_persisted_session_agent_model_resolves_legacy_gemini_rows() {
    // Arrange

    // Act
    let migrated_flash = parse_persisted_session_agent_model(None, "gemini-3.5-flash");
    let migrated_flash_lite = parse_persisted_session_agent_model(None, "gemini-3.5-flash-lite");

    // Assert
    assert_eq!(
        migrated_flash,
        AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash)
    );
    assert_eq!(
        migrated_flash_lite,
        AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini38Flash)
    );
}

#[test]
fn test_legacy_missing_and_invalid_agent_values_have_deterministic_fallbacks() {
    // Arrange
    let cases = [
        (None, "gpt-5.5", AgentKind::Codex, AgentModel::Gpt61Sol),
        (None, "qwen-plus", AgentKind::Harness, AgentModel::QwenPlus),
        (
            None,
            "gpt-oss-120b",
            AgentKind::Antigravity,
            AgentModel::GptOss120b,
        ),
        (
            None,
            "claude-opus-5-5",
            AgentKind::Claude,
            AgentModel::ClaudeOpus55,
        ),
        (
            Some("antigravity"),
            "claude-opus-5-5",
            AgentKind::Antigravity,
            AgentModel::ClaudeOpus55,
        ),
        (
            None,
            "chatgpt/gpt-6.1-sol",
            AgentKind::Harness,
            AgentModel::ChatGptGpt61Sol,
        ),
        (
            Some("harness"),
            "chatgpt/gpt-6-sol",
            AgentKind::Harness,
            AgentModel::ChatGptGpt6Sol,
        ),
        (
            Some("harness"),
            "gpt-6.1-sol",
            AgentKind::Harness,
            AgentModel::Gpt61Sol,
        ),
        (
            Some("unknown"),
            "unknown-model",
            AgentKind::Antigravity,
            AgentModel::Gemini4Neon,
        ),
        (
            Some(" "),
            "claude-sonnet-5-5",
            AgentKind::Claude,
            AgentModel::ClaudeSonnet55,
        ),
    ];

    // Act / Assert
    for (agent, model, expected_agent, expected_model) in cases {
        assert_eq!(
            parse_persisted_session_agent_model(agent, model),
            AgentSelection::new(expected_agent, expected_model)
        );
    }
}

#[test]
/// Round-trips GPT-6.2 selections through their stored agent and model
/// values, and keeps a stored GPT-6.1 Sol selection on GPT-6.1 Sol.
fn test_gpt_6_2_selections_round_trip_through_persisted_values() {
    // Arrange
    let selections = [
        AgentSelection::new(AgentKind::Codex, AgentModel::Gpt62Sol),
        AgentSelection::new(AgentKind::Codex, AgentModel::Gpt62Astra),
        AgentSelection::new(AgentKind::Harness, AgentModel::Gpt62Sol),
        AgentSelection::new(AgentKind::Harness, AgentModel::Gpt62Astra),
        AgentSelection::new(AgentKind::Harness, AgentModel::ChatGptGpt62Sol),
        AgentSelection::new(AgentKind::Harness, AgentModel::ChatGptGpt62Astra),
    ];

    // Act
    let restored = selections.map(|selection| {
        parse_persisted_session_agent_model(
            Some(selection.kind().to_string().as_str()),
            selection.model().as_str(),
        )
    });
    let legacy_sol = parse_persisted_session_agent_model(None, "gpt-6.2-sol");
    let legacy_astra = parse_persisted_session_agent_model(None, "gpt-6.2-astra");
    let stored_previous = parse_persisted_session_agent_model(Some("codex"), "gpt-6.1-sol");
    let model_only_astra = resolve_agent_kind_for_model(
        AgentModel::Gpt62Astra,
        &[AgentKind::Harness, AgentKind::Codex],
        AgentKind::Harness,
    );

    // Assert
    assert_eq!(restored, selections);
    assert_eq!(
        legacy_sol,
        AgentSelection::new(AgentKind::Codex, AgentModel::Gpt62Sol)
    );
    assert_eq!(
        legacy_astra,
        AgentSelection::new(AgentKind::Codex, AgentModel::Gpt62Astra)
    );
    assert_eq!(
        stored_previous,
        AgentSelection::new(AgentKind::Codex, AgentModel::Gpt61Sol)
    );
    // A model-only setting runs on the installed Codex CLI, not the
    // harness's API-billed provider.
    assert_eq!(model_only_astra, AgentKind::Codex);
}

#[test]
/// Round-trips `DeepSeek` selections through their stored agent and model
/// values, resolves a model-only value to the harness, and keeps stored
/// harness selections of earlier models unchanged.
fn test_deepseek_selections_round_trip_through_persisted_values() {
    // Arrange
    let selections = [
        AgentSelection::new(AgentKind::Harness, AgentModel::DeepSeekV4Pro),
        AgentSelection::new(AgentKind::Harness, AgentModel::DeepSeekFlash),
    ];

    // Act
    let restored = selections.map(|selection| {
        parse_persisted_session_agent_model(
            Some(selection.kind().to_string().as_str()),
            selection.model().as_str(),
        )
    });
    let model_only = parse_persisted_session_agent_model(None, "deepseek-flash");
    let stored_previous = parse_persisted_session_agent_model(Some("harness"), "kimi-k3");
    let on_codex = parse_persisted_session_agent_model(Some("codex"), "deepseek-v4-pro");

    // Assert
    assert_eq!(restored, selections);
    assert_eq!(
        selections.map(|selection| selection.model().as_str()),
        ["deepseek-v4-pro", "deepseek-flash"]
    );
    assert_eq!(
        model_only,
        AgentSelection::new(AgentKind::Harness, AgentModel::DeepSeekFlash)
    );
    assert_eq!(
        stored_previous,
        AgentSelection::new(AgentKind::Harness, AgentModel::KimiK3)
    );
    // Codex cannot run a DeepSeek model, so its default model takes over.
    assert_eq!(
        on_codex,
        AgentSelection::new(AgentKind::Codex, AgentKind::Codex.default_model())
    );
}

#[test]
/// Round-trips GLM, `MiniMax`, and Tencent selections through their stored
/// agent and model values, and resolves model-only values to the harness.
fn test_glm_minimax_and_tencent_selections_round_trip_through_persisted_values() {
    // Arrange
    let selections = [
        AgentSelection::new(AgentKind::Harness, AgentModel::Glm53),
        AgentSelection::new(AgentKind::Harness, AgentModel::Glm53Flash),
        AgentSelection::new(AgentKind::Harness, AgentModel::MiniMaxM31Flash),
        AgentSelection::new(AgentKind::Harness, AgentModel::Hy4Flash),
    ];

    // Act
    let restored = selections.map(|selection| {
        parse_persisted_session_agent_model(
            Some(selection.kind().to_string().as_str()),
            selection.model().as_str(),
        )
    });
    let model_only = selections
        .map(|selection| parse_persisted_session_agent_model(None, selection.model().as_str()));
    let on_claude = parse_persisted_session_agent_model(Some("claude"), "glm-5.3");

    // Assert
    assert_eq!(restored, selections);
    assert_eq!(model_only, selections);
    assert_eq!(
        selections.map(|selection| selection.model().as_str()),
        [
            "glm-5.3",
            "glm-5.3-flash",
            "MiniMax-M3.1-Flash",
            "hy4-flash"
        ]
    );
    // Claude cannot run a GLM model, so its default model takes over.
    assert_eq!(
        on_claude,
        AgentSelection::new(AgentKind::Claude, AgentKind::Claude.default_model())
    );
}

#[test]
/// Keeps Antigravity and harness Gemini 4 Neon selections apart through their
/// stored agent, which the shared `gemini-4-neon` id cannot tell apart, and
/// restores model-only rows on each model's owner.
fn test_gemini_selections_keep_their_stored_agent() {
    // Arrange
    let selections = [
        AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini4Neon),
        AgentSelection::new(AgentKind::Harness, AgentModel::Gemini4Neon),
        AgentSelection::new(AgentKind::Harness, AgentModel::Gemini4Carbon),
    ];

    // Act
    let restored = selections.map(|selection| {
        parse_persisted_session_agent_model(
            Some(selection.kind().to_string().as_str()),
            selection.model().as_str(),
        )
    });
    let model_only = ["gemini-4-neon", "gemini-4-carbon"]
        .map(|model| parse_persisted_session_agent_model(None, model));
    let carbon_on_antigravity =
        parse_persisted_session_agent_model(Some("antigravity"), "gemini-4-carbon");

    // Assert
    assert_eq!(restored, selections);
    assert_eq!(model_only, [selections[0], selections[2]]);
    assert_eq!(
        resolve_agent_kind_for_model(
            AgentModel::Gemini4Neon,
            &[AgentKind::Harness],
            AgentKind::Codex
        ),
        AgentKind::Harness
    );
    // Antigravity cannot run Gemini 4 Carbon, so its default model takes over.
    assert_eq!(
        carbon_on_antigravity,
        AgentSelection::new(AgentKind::Antigravity, AgentModel::Gemini4Neon)
    );
}
