//! Model catalog unit tests for building, role requirements, selector
//! resolution, price overrides, and environment-derived models and role
//! defaults. Environment-derived catalogs need both provider families.

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use std::collections::BTreeMap;
#[cfg(all(
    any(feature = "providers-compat", feature = "providers-openai"),
    not(all(feature = "providers-compat", feature = "providers-openai"))
))]
use std::env::VarError;
use std::error::Error;
#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
use std::ffi::OsString;
use std::num::NonZeroU32;
#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
use std::os::unix::ffi::OsStringExt as _;
use std::sync::Arc;
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use std::{env, fs};

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use ag_router::chatgpt::ChatGptAuthError;

use crate::catalog::{
    Capabilities, CatalogError, ModelCatalog, ModelId, ModelSelector, ModelSpec, Pricing,
    PricingSource, Role,
};
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use crate::chatgpt_sign_in_fixture::save_chatgpt_sign_in;
use crate::context::ContextBudgetError;
use crate::model::{MockModel, Model, ModelProfile};
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
use crate::provider::ModelConfigurationError;
#[cfg(any(feature = "providers-compat", feature = "providers-openai"))]
use crate::provider::ModelProvider;

const TEXT: &str = "host/text";
const VISION: &str = "host/vision";

/// Default-role table over host models: a text-only profiled model, an
/// unprofiled vision model, an uncataloged model, and a profiled vision
/// model.
#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
const HOST_ROLES: &[(Role, &[(ModelProvider, &str)])] = &[
    (
        Role::VISION,
        &[
            (ModelProvider::OpenAiCompatible, "text"),
            (ModelProvider::OpenAiCompatible, "unprofiled-vision"),
            (ModelProvider::OpenAiCompatible, "missing"),
            (ModelProvider::OpenAiCompatible, "vision"),
        ],
    ),
    (
        Role::SMART,
        &[
            (ModelProvider::OpenAiCompatible, "missing"),
            (ModelProvider::OpenAiCompatible, "text"),
        ],
    ),
];

/// Returns a model that declares `profile`.
fn profiled(profile: Option<ModelProfile>) -> Arc<dyn Model> {
    let mut model = MockModel::new();
    model.expect_profile().return_const(profile);

    Arc::new(model)
}

/// Returns a model that declares no profile.
fn model() -> Arc<dyn Model> {
    profiled(None)
}

fn host_profile() -> ModelProfile {
    ModelProfile::new(100_000).with_reserved_tokens(10_000)
}

fn image_input() -> Capabilities {
    Capabilities::NONE.with_image_input(true)
}

fn text_spec() -> ModelSpec {
    ModelSpec::new(TEXT).with_capabilities(Capabilities::NONE.with_tool_calls(true))
}

fn vision_spec() -> ModelSpec {
    ModelSpec::new(VISION)
        .with_capabilities(image_input().with_tool_calls(true))
        .with_profile(host_profile())
}

/// Returns a catalog of a text model and a vision model, with the text
/// model first among the smart candidates.
fn catalog() -> ModelCatalog {
    ModelCatalog::builder()
        .model(text_spec(), model())
        .model(vision_spec(), model())
        .assign(Role::SMART, [TEXT, VISION])
        .assign(Role::CHEAP, [TEXT])
        .build()
        .expect("catalog should build")
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
fn lookup(variables: &[(&str, &str)]) -> impl FnMut(&str) -> Result<String, env::VarError> + use<> {
    let variables = variables
        .iter()
        .map(|(name, value)| ((*name).to_string(), (*value).to_string()))
        .collect::<BTreeMap<_, _>>();

    move |name| {
        variables
            .get(name)
            .cloned()
            .ok_or(env::VarError::NotPresent)
    }
}

fn ids(candidates: &[ModelId]) -> Vec<&str> {
    candidates.iter().map(ModelId::as_str).collect()
}

fn spec_ids(catalog: &ModelCatalog) -> Vec<&str> {
    catalog.specs().map(|spec| spec.id().as_str()).collect()
}

#[test]
fn resolves_models_by_identifier_role_and_required_capability() {
    // Arrange
    let catalog = catalog();
    let needs_images = ModelSelector::Require {
        needs: image_input(),
        role: Role::SMART,
    };

    // Act
    let by_id = catalog
        .resolve(&ModelSelector::Id(ModelId::new(VISION)))
        .expect("cataloged identifier");
    let by_role = catalog
        .resolve(&ModelSelector::Role(Role::SMART))
        .expect("assigned role");
    let by_capability = catalog.resolve(&needs_images).expect("vision candidate");

    // Assert
    assert_eq!(by_id.id().as_str(), VISION);
    assert_eq!(by_id.spec(), &vision_spec());
    assert_eq!(by_role.id().as_str(), TEXT);
    assert_eq!(by_role.profile(), None);
    assert_eq!(by_role.context_budget(), None);
    assert_eq!(by_capability.id().as_str(), VISION);
    assert_eq!(by_capability.profile(), Some(host_profile()));
    assert_eq!(
        by_capability.context_budget(),
        Some(host_profile().context_budget().expect("valid profile"))
    );
    assert!(Arc::ptr_eq(&by_id.model(), &by_capability.model()));
    assert!(format!("{by_id:?}").contains("host/vision"));
}

#[test]
fn resolution_reports_unknown_models_unassigned_roles_and_missing_capabilities() {
    // Arrange
    let catalog = catalog();
    let needs_reasoning = ModelSelector::Require {
        needs: Capabilities::NONE.with_reasoning(true),
        role: Role::SMART,
    };

    // Act
    let unknown = catalog.resolve(&ModelSelector::Id(ModelId::new("host/missing")));
    let unassigned = catalog.resolve(&ModelSelector::Role(Role::FAST));
    let unassigned_require = catalog.resolve(&ModelSelector::Require {
        needs: Capabilities::NONE,
        role: Role::VISION,
    });
    let missing = catalog.resolve(&needs_reasoning);

    // Assert
    let unknown = unknown.expect_err("uncataloged identifier");
    assert!(matches!(&unknown, CatalogError::UnknownModel { id } if id.as_str() == "host/missing"));
    assert_eq!(unknown.to_string(), "model `host/missing` is not cataloged");
    let unassigned = unassigned.expect_err("role without candidates");
    assert!(matches!(&unassigned, CatalogError::UnassignedRole { role } if *role == Role::FAST));
    assert_eq!(
        unassigned.to_string(),
        "no model is assigned to the `fast` role"
    );
    assert!(matches!(
        unassigned_require,
        Err(CatalogError::UnassignedRole { role }) if role == Role::VISION
    ));
    let missing = missing.expect_err("no reasoning candidate");
    assert_eq!(
        missing.to_string(),
        "no `smart` model has the capabilities reasoning"
    );
}

#[test]
fn assignments_replace_earlier_ones_and_an_empty_assignment_removes_the_role() {
    // Arrange
    let builder = catalog().into_builder();

    // Act
    let catalog = builder
        .assign(Role::SMART, [VISION])
        .assign(Role::CHEAP, Vec::<ModelId>::new())
        .build()
        .expect("catalog should rebuild");

    // Assert
    assert_eq!(ids(catalog.candidates(&Role::SMART)), [VISION]);
    assert_eq!(catalog.candidates(&Role::CHEAP), []);
    assert_eq!(spec_ids(&catalog), [TEXT, VISION]);
    assert_eq!(
        catalog.spec(&ModelId::new(TEXT)).map(ModelSpec::id),
        Some(&ModelId::new(TEXT))
    );
    assert!(catalog.spec(&ModelId::new("host/missing")).is_none());
    assert_eq!(
        format!("{catalog:?}"),
        "ModelCatalog { models: [ModelId(\"host/text\"), ModelId(\"host/vision\")], requirements: \
         {Role(\"vision\"): Capabilities { flags: 1 }}, roles: {Role(\"smart\"): \
         [ModelId(\"host/vision\")]} }"
    );
}

#[test]
fn role_requirements_reject_incapable_candidates_and_are_replaceable() {
    // Arrange
    let builder = || {
        ModelCatalog::builder()
            .model(text_spec(), model())
            .model(vision_spec(), model())
    };

    // Act
    let text_vision = builder().assign(Role::VISION, [TEXT]).build();
    let text_review = builder()
        .require(Role::new("review"), Capabilities::NONE.with_reasoning(true))
        .assign(Role::new("review"), [TEXT])
        .build();
    let relaxed = builder()
        .require(Role::VISION, Capabilities::NONE)
        .assign(Role::VISION, [TEXT])
        .build()
        .expect("vision requirement removed");
    let vision = builder()
        .assign(Role::VISION, [VISION])
        .build()
        .expect("vision candidate reads images");

    // Assert
    let text_vision = text_vision.expect_err("text model cannot be a vision candidate");
    assert_eq!(
        text_vision.to_string(),
        "model `host/text` lacks the capabilities image_input the `vision` role requires"
    );
    assert!(matches!(
        text_review,
        Err(CatalogError::IncapableCandidate { id, needs, role })
            if id.as_str() == TEXT
                && needs == Capabilities::NONE.with_reasoning(true)
                && role == Role::new("review")
    ));
    assert_eq!(relaxed.requirement(&Role::VISION), Capabilities::NONE);
    assert_eq!(vision.requirement(&Role::VISION), image_input());
    assert_eq!(
        vision
            .into_builder()
            .build()
            .map(|catalog| catalog.requirement(&Role::VISION))
            .ok(),
        Some(image_input())
    );
    assert_eq!(catalog().requirement(&Role::SMART), Capabilities::NONE);
}

#[test]
fn specifications_without_a_profile_adopt_the_model_profile() {
    // Arrange
    let catalog = ModelCatalog::builder()
        .model(ModelSpec::new(TEXT), profiled(Some(host_profile())))
        .assign(Role::SMART, [TEXT])
        .build()
        .expect("catalog should build");

    // Act
    let handle = catalog
        .resolve(&ModelSelector::Role(Role::SMART))
        .expect("assigned role");

    // Assert
    assert_eq!(handle.profile(), Some(host_profile()));
    assert_eq!(handle.spec().context_window(), Some(100_000));
    assert_eq!(
        handle.context_budget(),
        Some(host_profile().context_budget().expect("valid profile"))
    );
}

#[test]
fn host_pricing_replaces_the_declared_prices_as_host_prices() {
    // Arrange
    let negotiated = Pricing::built_in(500_000, 1_500_000);

    // Act
    let catalog = ModelCatalog::builder()
        .model(text_spec().with_pricing(Pricing::built_in(1, 2)), model())
        .pricing(TEXT, negotiated)
        .build()
        .expect("catalog should build");

    // Assert
    let pricing = catalog
        .spec(&ModelId::new(TEXT))
        .and_then(ModelSpec::pricing)
        .expect("priced model");
    assert_eq!(pricing.input_per_mtok_micro_usd(), 500_000);
    assert_eq!(pricing.output_per_mtok_micro_usd(), 1_500_000);
    assert_eq!(pricing.source(), PricingSource::Host);
}

#[test]
fn build_rejects_duplicates_invalid_profiles_and_unknown_references() {
    // Arrange
    let invalid_profile = ModelSpec::new(TEXT).with_profile(ModelProfile::new(0));

    // Act
    let duplicate = ModelCatalog::builder()
        .model(text_spec(), model())
        .model(text_spec(), model())
        .build();
    let invalid = ModelCatalog::builder()
        .model(invalid_profile, model())
        .build();
    let unknown_candidate = ModelCatalog::builder()
        .model(text_spec(), model())
        .assign(Role::SMART, [VISION])
        .build();
    let unknown_pricing = ModelCatalog::builder()
        .pricing(VISION, Pricing::new(1, 1))
        .build();

    // Assert
    let duplicate = duplicate.expect_err("duplicate identifier");
    assert_eq!(
        duplicate.to_string(),
        "model `host/text` is cataloged twice"
    );
    let invalid = invalid.expect_err("empty window");
    assert_eq!(
        invalid.to_string(),
        format!(
            "model `host/text` declares an invalid context profile: {}",
            Error::source(&invalid).expect("budget failure")
        )
    );
    assert!(matches!(
        invalid,
        CatalogError::InvalidProfile {
            source: ContextBudgetError::ReservedOutputExceedsBudget { .. },
            ..
        }
    ));
    for error in [unknown_candidate, unknown_pricing] {
        assert!(matches!(
            error,
            Err(CatalogError::UnknownModel { id }) if id.as_str() == VISION
        ));
    }
}

#[test]
fn handles_of_one_entry_share_its_concurrency_cap() {
    // Arrange
    let capped = ModelCatalog::builder()
        .model(
            text_spec().with_max_concurrency(NonZeroU32::MIN.saturating_add(1)),
            model(),
        )
        .model(vision_spec(), model())
        .build()
        .expect("catalog should build");

    // Act
    let first = capped.resolve(&ModelSelector::Id(ModelId::new(TEXT)));
    let second = capped.resolve(&ModelSelector::Id(ModelId::new(TEXT)));
    let uncapped = capped.resolve(&ModelSelector::Id(ModelId::new(VISION)));

    // Assert
    let first = first
        .expect("cataloged")
        .concurrency()
        .expect("capped model");
    let second = second
        .expect("cataloged")
        .concurrency()
        .expect("capped model");
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(first.available_permits(), 2);
    assert!(uncapped.expect("cataloged").concurrency().is_none());
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn default_roles_keep_only_cataloged_profiled_and_capable_candidates() {
    // Arrange
    let host = |model: &str| ModelId::cataloged(ModelProvider::OpenAiCompatible, model);
    let catalog = ModelCatalog::builder()
        .model(ModelSpec::new(host("text")), profiled(Some(host_profile())))
        .model(
            ModelSpec::new(host("unprofiled-vision")).with_capabilities(image_input()),
            model(),
        )
        .model(
            ModelSpec::new(host("vision")).with_capabilities(image_input()),
            profiled(Some(host_profile())),
        )
        .build()
        .expect("catalog should build");

    // Act
    let catalog = ModelCatalog::assign_default_roles(catalog, HOST_ROLES)
        .build()
        .expect("default roles should build");

    // Assert
    assert_eq!(
        ids(catalog.candidates(&Role::VISION)),
        ["openai-compatible/vision"]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::SMART)),
        ["openai-compatible/text"]
    );
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn environment_assigns_deepseek_models_smart_and_cheap_roles() {
    // Arrange
    let environment = lookup(&[("DEEPSEEK_API_KEY", "deepseek-key")]);

    // Act
    let catalog = ModelCatalog::from_environment_with(environment).expect("valid environment");

    // Assert
    assert_eq!(
        spec_ids(&catalog),
        ["deepseek/deepseek-flash", "deepseek/deepseek-v4-pro"]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::SMART)),
        ["deepseek/deepseek-v4-pro"]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::CHEAP)),
        ["deepseek/deepseek-flash"]
    );
    // V4 Pro, the only smart candidate, reads no images.
    assert_eq!(ids(catalog.candidates(&Role::VISION)), Vec::<&str>::new());
    assert_eq!(ids(catalog.candidates(&Role::FAST)), Vec::<&str>::new());
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn environment_catalogs_configured_providers_with_default_roles() {
    // Arrange
    let environment = lookup(&[
        ("OPENAI_API_KEY", "openai-key"),
        ("DASHSCOPE_API_KEY", "qwen-key"),
        ("DASHSCOPE_BASE_URL", "https://dashscope.test/v1"),
        ("KIMI_API_KEY", "kimi-key"),
        ("KIMI_BASE_URL", "https://kimi.test/v1"),
    ]);

    // Act
    let catalog = ModelCatalog::from_environment_with(environment).expect("valid environment");

    // Assert
    assert_eq!(
        spec_ids(&catalog),
        [
            "kimi/kimi-k2.6",
            "kimi/kimi-k3",
            "kimi/kimi-k3.1-pro",
            "openai/gpt-5.3-codex",
            "openai/gpt-5.6-terra",
            "openai/gpt-6-astra",
            "openai/gpt-6-luna",
            "openai/gpt-6.1-sol",
            "openai/gpt-6.2-astra",
            "openai/gpt-6.2-sol",
            "qwen/qwen-plus",
            "qwen/qwen3.7-flash",
            "qwen/qwen3.8-flash",
            "qwen/qwen3.8-max",
        ]
    );
    // Kimi declares its profiles, so its models take their roles.
    assert_eq!(
        ids(catalog.candidates(&Role::SMART)),
        ["openai/gpt-6.1-sol", "kimi/kimi-k3"]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::CHEAP)),
        [
            "openai/gpt-6-luna",
            "qwen/qwen3.8-flash",
            "qwen/qwen3.7-flash",
            "kimi/kimi-k2.6"
        ]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::FAST)),
        [
            "openai/gpt-6-luna",
            "qwen/qwen3.8-flash",
            "qwen/qwen3.7-flash"
        ]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::VISION)),
        ["openai/gpt-6.1-sol", "kimi/kimi-k3"]
    );
    for role in [Role::SMART, Role::CHEAP, Role::FAST, Role::VISION] {
        for id in catalog.candidates(&role) {
            let handle = catalog
                .resolve(&ModelSelector::Id(id.clone()))
                .expect("cataloged candidate");
            assert!(handle.context_budget().is_some(), "{role} candidate {id}");
        }
    }
    let smart = catalog
        .resolve(&ModelSelector::Role(Role::SMART))
        .expect("default smart model");
    assert_eq!(smart.spec().provider(), Some(ModelProvider::OpenAi));
    assert_eq!(smart.spec().context_window(), Some(1_050_000));
    assert_eq!(
        smart
            .model()
            .metadata()
            .map(|metadata| metadata.model().to_string()),
        Some("gpt-6.1-sol".to_string())
    );
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[test]
fn environment_skips_a_provider_whose_required_key_is_blank() {
    // Arrange
    let blank = lookup(&[("ANTHROPIC_API_KEY", " "), ("OPENAI_API_KEY", "")]);

    // Act
    let catalog = ModelCatalog::from_environment_with(blank).expect("a blank key is unset");

    // Assert
    assert_eq!(catalog.specs().count(), 0);
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[test]
fn environment_catalogs_claude_models_after_other_role_candidates() {
    // Arrange
    let claude_only = lookup(&[("ANTHROPIC_API_KEY", "claude-key")]);
    let with_openai = lookup(&[
        ("ANTHROPIC_API_KEY", "claude-key"),
        ("OPENAI_API_KEY", "openai-key"),
    ]);

    // Act
    let claude_only = ModelCatalog::from_environment_with(claude_only).expect("valid environment");
    let with_openai = ModelCatalog::from_environment_with(with_openai).expect("valid environment");

    // Assert
    assert_eq!(
        spec_ids(&claude_only),
        [
            "anthropic/claude-fable-5-2",
            "anthropic/claude-haiku-5-5",
            "anthropic/claude-opus-5-5",
            "anthropic/claude-sonnet-5-5",
        ]
    );
    for role in [Role::SMART, Role::VISION] {
        assert_eq!(
            ids(claude_only.candidates(&role)),
            ["anthropic/claude-opus-5-5"],
            "{role}"
        );
    }
    for role in [Role::CHEAP, Role::FAST] {
        assert_eq!(
            ids(claude_only.candidates(&role)),
            ["anthropic/claude-haiku-5-5"],
            "{role}"
        );
    }
    assert_eq!(
        ids(with_openai.candidates(&Role::SMART)),
        ["openai/gpt-6.1-sol", "anthropic/claude-opus-5-5"]
    );
    assert_eq!(
        ids(with_openai.candidates(&Role::FAST)),
        ["openai/gpt-6-luna", "anthropic/claude-haiku-5-5"]
    );
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[test]
fn environment_ranks_deepseek_candidates_after_claude() {
    // Arrange
    let environment = lookup(&[
        ("ANTHROPIC_API_KEY", "claude-key"),
        ("DEEPSEEK_API_KEY", "deepseek-key"),
    ]);

    // Act
    let catalog = ModelCatalog::from_environment_with(environment).expect("valid environment");

    // Assert
    assert_eq!(
        ids(catalog.candidates(&Role::SMART)),
        ["anthropic/claude-opus-5-5", "deepseek/deepseek-v4-pro"]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::CHEAP)),
        ["anthropic/claude-haiku-5-5", "deepseek/deepseek-flash"]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::VISION)),
        ["anthropic/claude-opus-5-5"]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::FAST)),
        ["anthropic/claude-haiku-5-5"]
    );
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn environment_assigns_zai_models_smart_and_cheap_roles() {
    // Arrange
    let environment = lookup(&[("ZAI_API_KEY", "zai-key")]);

    // Act
    let catalog = ModelCatalog::from_environment_with(environment).expect("valid environment");

    // Assert
    assert_eq!(spec_ids(&catalog), ["zai/glm-5.3", "zai/glm-5.3-flash"]);
    assert_eq!(ids(catalog.candidates(&Role::SMART)), ["zai/glm-5.3"]);
    assert_eq!(ids(catalog.candidates(&Role::CHEAP)), ["zai/glm-5.3-flash"]);
    // GLM-5.3, the only smart candidate, reads no images.
    assert_eq!(ids(catalog.candidates(&Role::VISION)), Vec::<&str>::new());
    assert_eq!(ids(catalog.candidates(&Role::FAST)), Vec::<&str>::new());
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[test]
fn environment_ranks_zai_candidates_after_every_other_provider() {
    // Arrange
    let others = [
        ("ANTHROPIC_API_KEY", "claude-key"),
        ("DASHSCOPE_API_KEY", "qwen-key"),
        ("DASHSCOPE_BASE_URL", "https://dashscope.test/v1"),
        ("DEEPSEEK_API_KEY", "deepseek-key"),
        ("KIMI_API_KEY", "kimi-key"),
        ("MODEL_API_KEY", "muse-key"),
        ("OPENAI_API_KEY", "openai-key"),
    ];
    let mut with_zai = others.to_vec();
    with_zai.push(("ZAI_API_KEY", "zai-key"));
    let roles = [Role::SMART, Role::CHEAP, Role::FAST, Role::VISION];

    // Act
    let before = ModelCatalog::from_environment_with(lookup(&others)).expect("valid environment");
    let after = ModelCatalog::from_environment_with(lookup(&with_zai)).expect("valid environment");

    // Assert
    let smart = ids(after.candidates(&Role::SMART));
    let cheap = ids(after.candidates(&Role::CHEAP));
    assert_eq!(smart.last(), Some(&"zai/glm-5.3"));
    assert_eq!(cheap.last(), Some(&"zai/glm-5.3-flash"));
    assert_eq!(smart[smart.len() - 2], "deepseek/deepseek-v4-pro");
    assert_eq!(cheap[cheap.len() - 2], "deepseek/deepseek-flash");
    // Adding the key changes no role's default.
    for role in roles {
        let resolved = |catalog: &ModelCatalog| {
            catalog
                .resolve(&ModelSelector::Role(role.clone()))
                .expect("default model")
                .id()
                .clone()
        };
        assert_eq!(resolved(&after), resolved(&before), "{role}");
    }
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[test]
fn environment_ranks_minimax_last_among_cheap_candidates() {
    // Arrange
    let alone = lookup(&[("MINIMAX_API_KEY", "minimax-key")]);
    let others = [
        ("ANTHROPIC_API_KEY", "claude-key"),
        ("DEEPSEEK_API_KEY", "deepseek-key"),
        ("KIMI_API_KEY", "kimi-key"),
        ("MODEL_API_KEY", "muse-key"),
        ("OPENAI_API_KEY", "openai-key"),
        ("ZAI_API_KEY", "zai-key"),
    ];
    let mut with_minimax = others.to_vec();
    with_minimax.push(("MINIMAX_API_KEY", "minimax-key"));
    let roles = [Role::SMART, Role::CHEAP, Role::FAST, Role::VISION];

    // Act
    let only = ModelCatalog::from_environment_with(alone).expect("valid environment");
    let before = ModelCatalog::from_environment_with(lookup(&others)).expect("valid environment");
    let after =
        ModelCatalog::from_environment_with(lookup(&with_minimax)).expect("valid environment");

    // Assert
    assert_eq!(spec_ids(&only), ["minimax/MiniMax-M3.1-Flash"]);
    assert_eq!(
        ids(only.candidates(&Role::CHEAP)),
        ["minimax/MiniMax-M3.1-Flash"]
    );
    for role in [Role::SMART, Role::FAST, Role::VISION] {
        assert_eq!(ids(only.candidates(&role)), Vec::<&str>::new(), "{role}");
    }
    let cheap = ids(after.candidates(&Role::CHEAP));
    assert_eq!(cheap.last(), Some(&"minimax/MiniMax-M3.1-Flash"));
    assert_eq!(cheap[cheap.len() - 2], "zai/glm-5.3-flash");
    // Adding the key changes no role's default.
    for role in roles {
        let resolved = |catalog: &ModelCatalog| {
            catalog
                .resolve(&ModelSelector::Role(role.clone()))
                .expect("default model")
                .id()
                .clone()
        };
        assert_eq!(resolved(&after), resolved(&before), "{role}");
    }
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[test]
fn environment_ranks_tencent_hy4_flash_last_among_cheap_candidates() {
    // Arrange
    let alone = lookup(&[("TOKENHUB_API_KEY", "tokenhub-key")]);
    let others = [
        ("ANTHROPIC_API_KEY", "claude-key"),
        ("DEEPSEEK_API_KEY", "deepseek-key"),
        ("OPENAI_API_KEY", "openai-key"),
        ("ZAI_API_KEY", "zai-key"),
    ];
    let mut with_tencent = others.to_vec();
    with_tencent.push(("TOKENHUB_API_KEY", "tokenhub-key"));
    let roles = [Role::SMART, Role::CHEAP, Role::FAST, Role::VISION];

    // Act
    let catalog = ModelCatalog::from_environment_with(alone).expect("valid environment");
    let before = ModelCatalog::from_environment_with(lookup(&others)).expect("valid environment");
    let after =
        ModelCatalog::from_environment_with(lookup(&with_tencent)).expect("valid environment");

    // Assert
    assert_eq!(spec_ids(&catalog), ["tencent/hy4-flash"]);
    assert_eq!(ids(catalog.candidates(&Role::CHEAP)), ["tencent/hy4-flash"]);
    for role in [Role::SMART, Role::FAST, Role::VISION] {
        assert_eq!(ids(catalog.candidates(&role)), Vec::<&str>::new(), "{role}");
    }
    let cheap = ids(after.candidates(&Role::CHEAP));
    assert_eq!(cheap.last(), Some(&"tencent/hy4-flash"));
    assert_eq!(cheap[cheap.len() - 2], "zai/glm-5.3-flash");
    // Adding the key changes no role's default.
    for role in roles {
        let resolved = |catalog: &ModelCatalog| {
            catalog
                .resolve(&ModelSelector::Role(role.clone()))
                .expect("default model")
                .id()
                .clone()
        };
        assert_eq!(resolved(&after), resolved(&before), "{role}");
    }
}

#[cfg(all(
    feature = "providers-anthropic",
    feature = "providers-compat",
    feature = "providers-openai"
))]
#[test]
fn environment_ranks_gemini_4_carbon_last_among_smart_candidates() {
    // Arrange
    let alone = lookup(&[("GEMINI_API_KEY", "gemini-key")]);
    let others = [
        ("ANTHROPIC_API_KEY", "claude-key"),
        ("DEEPSEEK_API_KEY", "deepseek-key"),
        ("OPENAI_API_KEY", "openai-key"),
        ("ZAI_API_KEY", "zai-key"),
    ];
    let mut with_gemini = others.to_vec();
    with_gemini.push(("GEMINI_API_KEY", "gemini-key"));
    let roles = [Role::SMART, Role::CHEAP, Role::FAST, Role::VISION];

    // Act
    let catalog = ModelCatalog::from_environment_with(alone).expect("valid environment");
    let before = ModelCatalog::from_environment_with(lookup(&others)).expect("valid environment");
    let after =
        ModelCatalog::from_environment_with(lookup(&with_gemini)).expect("valid environment");

    // Assert
    assert_eq!(
        spec_ids(&catalog),
        ["gemini/gemini-4-carbon", "gemini/gemini-4-neon"]
    );
    for role in [Role::SMART, Role::VISION] {
        assert_eq!(
            ids(catalog.candidates(&role)),
            ["gemini/gemini-4-carbon"],
            "{role}"
        );
    }
    for role in [Role::CHEAP, Role::FAST] {
        assert_eq!(ids(catalog.candidates(&role)), Vec::<&str>::new(), "{role}");
    }
    let smart = ids(after.candidates(&Role::SMART));
    assert_eq!(smart.last(), Some(&"gemini/gemini-4-carbon"));
    assert_eq!(smart[smart.len() - 2], "zai/glm-5.3");
    // Adding the key changes no role's default.
    for role in roles {
        let resolved = |catalog: &ModelCatalog| {
            catalog
                .resolve(&ModelSelector::Role(role.clone()))
                .expect("default model")
                .id()
                .clone()
        };
        assert_eq!(resolved(&after), resolved(&before), "{role}");
    }
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn environment_skips_a_provider_whose_required_base_url_is_absent() {
    // Arrange
    let environment = lookup(&[("DASHSCOPE_API_KEY", "qwen-key")]);

    // Act
    let catalog = ModelCatalog::from_environment_with(environment).expect("valid environment");

    // Assert
    assert_eq!(catalog.specs().count(), 0);
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn environment_reads_a_chatgpt_sign_in_at_a_host_chosen_path() {
    // Arrange
    let directory = tempfile::tempdir().expect("temporary directory");
    let auth_file = directory.path().join("host/chatgpt.json");
    std::fs::create_dir_all(auth_file.parent().expect("host directory")).expect("directory");
    save_chatgpt_sign_in(&auth_file);
    let environment = lookup(&[("MODEL_API_KEY", "muse-key")]);

    // Act
    let unset = ModelCatalog::from_environment_with_auth_file(
        lookup(&[("MODEL_API_KEY", "muse-key")]),
        None,
    )
    .expect("valid environment");
    let injected = ModelCatalog::from_environment_with_auth_file(environment, Some(&auth_file))
        .expect("valid environment");

    // Assert
    // Without the path the plan-billed models are skipped; with it they
    // stay the first candidates.
    assert_eq!(ids(unset.candidates(&Role::SMART)), ["muse/muse-spark-1.3"]);
    assert_eq!(
        ids(injected.candidates(&Role::SMART)),
        ["chatgpt/gpt-6.1-sol", "muse/muse-spark-1.3"]
    );
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn environment_prefers_plan_billed_chatgpt_models_when_signed_in() {
    // Arrange
    let directory = tempfile::tempdir().expect("temporary directory");
    let auth_file = directory.path().join("chatgpt.json");
    save_chatgpt_sign_in(&auth_file);
    let auth_file = auth_file.to_string_lossy().into_owned();
    let environment = lookup(&[
        ("CHATGPT_AUTH_FILE", auth_file.as_str()),
        ("MODEL_API_KEY", "muse-key"),
    ]);

    // Act
    let catalog = ModelCatalog::from_environment_with(environment).expect("valid environment");

    // Assert
    assert_eq!(catalog.specs().count(), 11);
    assert_eq!(
        ids(catalog.candidates(&Role::SMART)),
        ["chatgpt/gpt-6.1-sol", "muse/muse-spark-1.3"]
    );
    assert_eq!(
        ids(catalog.candidates(&Role::CHEAP)),
        ["chatgpt/gpt-6-luna"]
    );
    assert_eq!(
        catalog
            .spec(&ModelId::new("chatgpt/gpt-6-luna"))
            .and_then(ModelSpec::pricing),
        None
    );
    assert!(catalog.spec(&ModelId::new("muse/muse-spark-1.3")).is_some());
    assert!(
        catalog
            .spec(&ModelId::new("muse/muse-spark-1.3-contributor"))
            .is_none()
    );
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn environment_skips_chatgpt_without_a_stored_sign_in() {
    // Arrange
    let directory = tempfile::tempdir().expect("temporary directory");
    let auth_file = directory.path().join("missing.json");
    let auth_file = auth_file.to_string_lossy().into_owned();
    let environment = lookup(&[("CHATGPT_AUTH_FILE", auth_file.as_str())]);

    // Act
    let catalog = ModelCatalog::from_environment_with(environment).expect("not signed in");

    // Assert
    assert_eq!(catalog.specs().count(), 0);
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn environment_reports_a_broken_chatgpt_sign_in() {
    // Arrange
    let directory = tempfile::tempdir().expect("temporary directory");
    let auth_file = directory.path().join("chatgpt.json");
    fs::write(&auth_file, "not json").expect("corrupt credentials should save");
    let auth_file = auth_file.to_string_lossy().into_owned();
    let environment = lookup(&[("CHATGPT_AUTH_FILE", auth_file.as_str())]);

    // Act
    let error = ModelCatalog::from_environment_with(environment).expect_err("corrupt sign-in");

    // Assert
    assert!(matches!(
        error,
        CatalogError::Configuration {
            provider: ModelProvider::ChatGpt,
            source: ModelConfigurationError::SignIn(ChatGptAuthError::InvalidCredentials { .. }),
        }
    ));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn empty_environment_catalogs_nothing() {
    // Arrange
    let environment = lookup(&[]);

    // Act
    let catalog = ModelCatalog::from_environment_with(environment).expect("nothing configured");

    // Assert
    assert_eq!(catalog.specs().count(), 0);
    assert!(matches!(
        catalog.resolve(&ModelSelector::Role(Role::SMART)),
        Err(CatalogError::UnassignedRole { .. })
    ));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn environment_reports_an_invalid_configured_provider() {
    // Arrange
    let invalid_base_url = |name: &str| match name {
        "OPENAI_API_KEY" => Ok("openai-key".to_string()),
        "OPENAI_BASE_URL" => Err(env::VarError::NotUnicode(OsString::from_vec(vec![0xff]))),
        _ => Err(env::VarError::NotPresent),
    };
    let invalid_api_key = |name: &str| match name {
        "OPENAI_API_KEY" => Err(env::VarError::NotUnicode(OsString::from_vec(vec![0xff]))),
        _ => Err(env::VarError::NotPresent),
    };

    // Act
    let base_url = ModelCatalog::from_environment_with(invalid_base_url).expect_err("base URL");
    let api_key = ModelCatalog::from_environment_with(invalid_api_key).expect_err("API key");

    // Assert
    assert_eq!(base_url.to_string(), "cannot catalog openai models");
    assert!(matches!(
        base_url,
        CatalogError::Configuration {
            provider: ModelProvider::OpenAi,
            source: ModelConfigurationError::Environment { .. },
        }
    ));
    assert!(matches!(
        api_key,
        CatalogError::Configuration {
            provider: ModelProvider::OpenAi,
            source: ModelConfigurationError::ApiKey { .. },
        }
    ));
}

#[cfg(all(feature = "providers-compat", feature = "providers-openai"))]
#[test]
fn process_environment_catalog_delegates_to_the_process_environment() {
    // Arrange
    let catalog_ids = |catalog: Result<ModelCatalog, CatalogError>| -> Result<Vec<String>, String> {
        catalog
            .map(|catalog| catalog.specs().map(|spec| spec.id().to_string()).collect())
            .map_err(|error| error.to_string())
    };

    // Act
    let process = catalog_ids(ModelCatalog::from_environment());
    let injected = catalog_ids(ModelCatalog::from_environment_with(|name| env::var(name)));

    // Assert
    assert_eq!(process, injected);
}

#[cfg(all(
    any(feature = "providers-compat", feature = "providers-openai"),
    not(all(feature = "providers-compat", feature = "providers-openai"))
))]
#[test]
fn environment_skips_a_disabled_family_with_broken_credentials() {
    // Arrange
    let mut disabled_lookups = Vec::new();
    let environment = |name: &str| {
        let provider = ModelProvider::all().iter().find(|provider| {
            name == provider.api_key_environment() || name == provider.base_url_environment()
        });
        match provider {
            Some(provider) if !provider.is_enabled() => {
                disabled_lookups.push(name.to_string());

                Err(VarError::NotUnicode(OsString::from_vec(vec![0xff])))
            }
            Some(provider) if name == provider.api_key_environment() => {
                Ok("provider-key".to_string())
            }
            Some(_) => Ok("https://provider.example/v1".to_string()),
            None => Err(VarError::NotPresent),
        }
    };

    // Act
    let catalog = ModelCatalog::from_environment_with(environment)
        .expect("a disabled family's broken credentials should be skipped");

    // Assert
    assert!(disabled_lookups.is_empty(), "{disabled_lookups:?}");
    assert!(catalog.specs().count() > 0);
    assert!(
        catalog
            .specs()
            .all(|spec| spec.provider().is_some_and(ModelProvider::is_enabled))
    );
    let candidates: Vec<_> = [Role::SMART, Role::CHEAP, Role::FAST, Role::VISION]
        .iter()
        .flat_map(|role| catalog.candidates(role))
        .collect();
    assert_ne!(candidates, Vec::<&ModelId>::new());
    for id in candidates {
        let provider = catalog.spec(id).and_then(ModelSpec::provider);
        assert!(provider.is_some_and(ModelProvider::is_enabled), "{id}");
    }
}
