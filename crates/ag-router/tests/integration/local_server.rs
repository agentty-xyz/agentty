//! Local model server discovery against recorded Ollama and `OpenAI` API
//! shapes.

use ag_router::{
    HttpClientError, LocalInventory, LocalServer, LocalServerError, LocalServerKind, RunningModel,
};
use serde_json::json;
use wiremock::matchers::{bearer_token, body_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A model's context window, identifier, loaded context window, and tool
/// support.
type ModelFields<'a> = (Option<u64>, &'a str, Option<u64>, Option<bool>);

/// Returns a client for `server`'s `/v1` endpoint.
fn local_server(server: &MockServer) -> Result<LocalServer, HttpClientError> {
    LocalServer::new(format!("{}/v1/", server.uri()), None)
}

/// Mounts `GET {route}` answering `body`.
async fn mount_get(server: &MockServer, route: &str, body: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(route))
        .respond_with(ResponseTemplate::new(200).set_body_json(body))
        .mount(server)
        .await;
}

#[tokio::test]
async fn ollama_inventory_reads_tags_capabilities_and_loaded_windows() {
    // Arrange
    let server = MockServer::start().await;
    mount_get(
        &server,
        "/api/tags",
        json!({"models": [
            {
                "name": "qwen3:latest",
                "details": {"context_length": 40960},
                "capabilities": ["completion", "tools", "thinking"]
            },
            {
                "name": "gemma:latest",
                "details": {"context_length": 8192},
                "capabilities": ["completion"]
            },
            {
                "name": "nomic-embed-text:latest",
                "details": {"context_length": 2048},
                "capabilities": ["embedding"]
            }
        ]}),
    )
    .await;
    mount_get(
        &server,
        "/api/ps",
        json!({"models": [{"name": "qwen3:latest", "context_length": 4096}]}),
    )
    .await;

    // Act
    let inventory = local_server(&server)
        .expect("local server builds")
        .inventory()
        .await;

    // Assert
    let inventory = inventory.expect("Ollama answers");
    assert_eq!(inventory.kind, LocalServerKind::Ollama);
    assert_eq!(
        model_fields(&inventory),
        [
            (Some(40_960), "qwen3:latest", Some(4096), Some(true)),
            (Some(8192), "gemma:latest", None, Some(false)),
        ]
    );
}

/// Returns each model's fields in the inventory's order.
fn model_fields(inventory: &LocalInventory) -> Vec<ModelFields<'_>> {
    inventory
        .models
        .iter()
        .map(|model| {
            (
                model.context_window,
                model.id.as_str(),
                model.loaded_context_window,
                model.supports_tools,
            )
        })
        .collect()
}

#[tokio::test]
async fn older_ollama_tags_are_completed_from_show() {
    // Arrange
    let server = MockServer::start().await;
    mount_get(
        &server,
        "/api/tags",
        json!({"models": [{"name": "llama3.2:3b", "details": {}}, {"name": "broken:latest"}]}),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .and(body_json(json!({"model": "llama3.2:3b"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "capabilities": ["completion", "tools"],
            "model_info": {"general.architecture": "llama", "llama.context_length": 131_072}
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/show"))
        .and(body_json(json!({"model": "broken:latest"})))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;

    // Act
    let inventory = local_server(&server)
        .expect("local server builds")
        .inventory()
        .await
        .expect("Ollama answers");

    // Assert
    assert_eq!(inventory.kind, LocalServerKind::Ollama);
    assert_eq!(
        model_fields(&inventory),
        [
            (Some(131_072), "llama3.2:3b", None, Some(true)),
            (None, "broken:latest", None, None),
        ]
    );
}

#[tokio::test]
async fn other_servers_are_listed_through_the_models_api_with_credentials() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(bearer_token("local-key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "object": "list",
            "data": [
                {"id": "Qwen/Qwen3-8B", "object": "model", "max_model_len": 32768},
                {"id": "local-model", "object": "model"}
            ]
        })))
        .mount(&server)
        .await;
    let local_server = LocalServer::new(format!("{}/v1", server.uri()), Some("local-key".into()))
        .expect("local server builds");

    // Act
    let inventory = local_server.inventory().await.expect("models API answers");

    // Assert
    assert_eq!(inventory.kind, LocalServerKind::OpenAiCompatible);
    assert_eq!(
        LocalServerKind::OpenAiCompatible.display_name(),
        "OpenAI-compatible server"
    );
    assert_eq!(LocalServerKind::Ollama.display_name(), "Ollama");
    assert_eq!(
        model_fields(&inventory),
        [
            (Some(32_768), "Qwen/Qwen3-8B", Some(32_768), None),
            (None, "local-model", None, None),
        ]
    );
}

#[tokio::test]
async fn an_unreachable_server_reports_an_error() {
    // Arrange: nothing can listen on port 0, whereas a port freed after
    // binding can be taken by another test's server before the request.
    let base_url = "http://127.0.0.1:0/v1";

    // Act
    let inventory = LocalServer::new(base_url, Some(" ".into()))
        .expect("local server builds")
        .inventory()
        .await;

    // Assert
    assert!(matches!(inventory, Err(LocalServerError::Request { .. })));
}

#[tokio::test]
async fn a_failing_models_api_reports_its_status() {
    // Arrange
    let server = MockServer::start().await;

    // Act
    let error = local_server(&server)
        .expect("local server builds")
        .inventory()
        .await
        .expect_err("no API answers");

    // Assert
    assert!(matches!(
        error,
        LocalServerError::Status { status: 404, .. }
    ));
    assert_eq!(
        error.to_string(),
        format!("{} returned HTTP 404", server.uri())
    );
}

#[tokio::test]
async fn running_window_of_a_loaded_ollama_model_comes_from_ps() {
    // Arrange
    let server = MockServer::start().await;
    mount_get(
        &server,
        "/api/ps",
        json!({"models": [{"name": "qwen3:latest", "context_length": 32768}]}),
    )
    .await;

    // Act
    let window = local_server(&server)
        .expect("local server builds")
        .running_context_window("qwen3:latest")
        .await;

    // Assert
    assert_eq!(window.expect("Ollama answers"), Some(32_768));
}

#[tokio::test]
async fn running_window_loads_an_unloaded_ollama_model_first() {
    // Arrange
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/ps"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"models": []})))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/generate"))
        .and(body_json(json!({"model": "qwen3:latest"})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "model": "qwen3:latest", "response": "", "done": true, "done_reason": "load"
        })))
        .expect(1)
        .mount(&server)
        .await;
    mount_get(
        &server,
        "/api/ps",
        json!({"models": [{"name": "qwen3:latest", "context_length": 4096}]}),
    )
    .await;

    // Act
    let window = local_server(&server)
        .expect("local server builds")
        .running_context_window("qwen3:latest")
        .await;

    // Assert
    assert_eq!(window.expect("Ollama answers"), Some(4096));
}

#[tokio::test]
async fn running_window_of_other_servers_comes_from_the_models_api() {
    // Arrange
    let server = MockServer::start().await;
    mount_get(
        &server,
        "/v1/models",
        json!({"data": [{"id": "Qwen/Qwen3-8B", "max_model_len": 16384}]}),
    )
    .await;

    // Act
    let known = local_server(&server)
        .expect("local server builds")
        .running_context_window("Qwen/Qwen3-8B")
        .await;
    let unknown = local_server(&server)
        .expect("local server builds")
        .running_context_window("other")
        .await;

    // Assert
    assert_eq!(known.expect("models API answers"), Some(16_384));
    assert_eq!(unknown.expect("models API answers"), None);
}

#[tokio::test]
async fn running_model_reads_every_window_field_of_the_models_api() {
    // Arrange
    let server = MockServer::start().await;
    mount_get(
        &server,
        "/v1/models",
        json!({"data": [
            {"id": "context-length", "context_length": 1_048_576},
            {"id": "context-window", "context_window": 200_000},
            {"id": "loaded-context-length", "loaded_context_length": 8192},
            {"id": "max-context-length", "max_context_length": 131_072},
            {"id": "max-model-len", "max_model_len": 32_768},
            {"id": "top-provider", "top_provider": {"context_length": 65_536}}
        ]}),
    )
    .await;
    let local_server = local_server(&server).expect("local server builds");

    // Act
    let mut windows = Vec::new();
    for model in [
        "context-length",
        "context-window",
        "loaded-context-length",
        "max-context-length",
        "max-model-len",
        "top-provider",
    ] {
        windows.push(
            local_server
                .running_model(model)
                .await
                .expect("models API answers"),
        );
    }

    // Assert
    // Assert: the server enforces the two windows it runs a model with.
    assert_eq!(
        windows,
        [
            Some(RunningModel::listed(1_048_576, None)),
            Some(RunningModel::listed(200_000, None)),
            Some(RunningModel::loaded(8192)),
            Some(RunningModel::listed(131_072, None)),
            Some(RunningModel::loaded(32_768)),
            Some(RunningModel::listed(65_536, None)),
        ]
    );
}

#[tokio::test]
async fn running_model_takes_the_smallest_window_and_response_limit_listed() {
    // Arrange: `OpenRouter`'s shape, where the top provider serves less than
    // the model supports, and a server listing a loaded window below the
    // model's maximum.
    let server = MockServer::start().await;
    mount_get(
        &server,
        "/v1/models",
        json!({"data": [
            {
                "id": "vendor/model",
                "context_length": 1_048_576,
                "top_provider": {
                    "context_length": 262_144,
                    "max_completion_tokens": 65_536,
                    "is_moderated": false
                }
            },
            {
                "id": "local-model",
                "max_context_length": 131_072,
                "loaded_context_length": 4096,
                "max_output_tokens": 2048,
                "max_completion_tokens": 1024
            },
            {"id": "enforced", "context_length": 8192, "max_model_len": 32_768}
        ]}),
    )
    .await;
    let local_server = local_server(&server).expect("local server builds");

    // Act
    let routed = local_server.running_model("vendor/model").await;
    let loaded = local_server.running_model("local-model").await;
    let enforced = local_server.running_model("enforced").await;
    let inventory = local_server.inventory().await.expect("models API answers");

    // Assert
    assert_eq!(
        routed.expect("models API answers"),
        Some(RunningModel::listed(262_144, Some(65_536)))
    );
    // The window the server runs counts, not the smaller or larger one the
    // model supports.
    assert_eq!(
        loaded.expect("models API answers").map(|running| (
            running.context_window,
            running.is_loaded,
            running.max_output_tokens
        )),
        Some((4096, true, Some(1024)))
    );
    assert_eq!(
        enforced.expect("models API answers"),
        Some(RunningModel::loaded(32_768))
    );
    assert_eq!(
        inventory
            .models
            .iter()
            .map(|model| (
                model.loaded_context_window,
                model.is_loaded,
                model.max_output_tokens
            ))
            .collect::<Vec<_>>(),
        [
            (Some(262_144), false, Some(65_536)),
            (Some(4096), true, Some(1024)),
            (Some(32_768), true, None)
        ]
    );
}

#[tokio::test]
async fn running_model_ignores_malformed_windows_and_missing_models() {
    // Arrange
    let server = MockServer::start().await;
    mount_get(
        &server,
        "/v1/models",
        json!({"data": [
            {"id": "text", "context_length": "32768"},
            {"id": "zero", "context_length": 0},
            {"id": "negative", "context_window": -4096},
            {"id": "fraction", "max_model_len": 4096.5},
            {"id": "null", "context_length": null, "top_provider": "unknown"},
            {"id": "unreported"},
            {
                "id": "partly-valid",
                "context_length": "large",
                "max_model_len": 16_384,
                "max_completion_tokens": -1
            }
        ]}),
    )
    .await;
    let local_server = local_server(&server).expect("local server builds");

    // Act
    let mut windows = Vec::new();
    for model in [
        "text",
        "zero",
        "negative",
        "fraction",
        "null",
        "unreported",
        "missing",
    ] {
        windows.push(
            local_server
                .running_model(model)
                .await
                .expect("models API answers"),
        );
    }
    let partly_valid = local_server.running_model("partly-valid").await;

    // Assert
    assert_eq!(windows, [None; 7]);
    assert_eq!(
        partly_valid.expect("models API answers"),
        Some(RunningModel::loaded(16_384))
    );
}

#[tokio::test]
async fn running_model_reports_an_unreadable_models_api() {
    // Arrange
    let not_json = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>Sign in</html>"))
        .mount(&not_json)
        .await;
    let failing = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&failing)
        .await;

    // Act
    let undecoded = local_server(&not_json)
        .expect("local server builds")
        .running_model("model")
        .await;
    let failed = local_server(&failing)
        .expect("local server builds")
        .running_model("model")
        .await;

    // Assert
    assert!(matches!(undecoded, Err(LocalServerError::Request { .. })));
    assert!(matches!(
        failed,
        Err(LocalServerError::Status { status: 500, .. })
    ));
}

#[tokio::test]
async fn running_model_of_ollama_is_the_loaded_window_not_the_model_maximum() {
    // Arrange: the model supports 131,072 tokens and is served with 4,096.
    let server = MockServer::start().await;
    mount_get(
        &server,
        "/api/tags",
        json!({"models": [{
            "name": "qwen3:latest",
            "details": {"context_length": 131_072},
            "capabilities": ["completion", "tools"]
        }]}),
    )
    .await;
    mount_get(
        &server,
        "/api/ps",
        json!({"models": [{"name": "qwen3:latest", "context_length": 4096}]}),
    )
    .await;

    // Act
    let running = local_server(&server)
        .expect("local server builds")
        .running_model("qwen3:latest")
        .await;

    // Assert
    assert_eq!(
        running.expect("Ollama answers"),
        Some(RunningModel::loaded_by_ollama(4096))
    );
    assert!(RunningModel::loaded(4096).is_loaded);
    assert!(!RunningModel::listed(4096, None).is_loaded);
    assert_eq!(
        [
            RunningModel::loaded_by_ollama(4096).server,
            RunningModel::loaded(4096).server,
            RunningModel::listed(4096, None).server
        ],
        [
            LocalServerKind::Ollama,
            LocalServerKind::OpenAiCompatible,
            LocalServerKind::OpenAiCompatible
        ]
    );
}

#[tokio::test]
async fn running_window_reports_a_failed_ollama_load() {
    // Arrange
    let server = MockServer::start().await;
    mount_get(&server, "/api/ps", json!({"models": []})).await;
    Mock::given(method("POST"))
        .and(path("/api/generate"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;

    // Act
    let window = local_server(&server)
        .expect("local server builds")
        .running_context_window("missing")
        .await;

    // Assert
    assert!(matches!(
        window,
        Err(LocalServerError::Status { status: 404, .. })
    ));
}
