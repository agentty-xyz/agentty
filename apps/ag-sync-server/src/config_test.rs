use std::path::{Path, PathBuf};

use clap::Parser;

use crate::config::{Cli, Command, Fetch, InvalidEmbedding, InvalidStore, ModelCommand, Serve};
use crate::serve::{EmbeddingChoice, StoreChoice};

/// The model refused by an unknown name, which every remote test shares.
const KEY: &str = "test-key-not-a-secret";

/// Parses `ag-sync serve` with `arguments`.
fn serve(arguments: &[&str]) -> Serve {
    let mut line = vec!["ag-sync", "serve"];
    line.extend_from_slice(arguments);
    let command = Cli::try_parse_from(line)
        .expect("`ag-sync serve` parses")
        .command;

    match command {
        Command::Serve(serve) => Some(*serve),
        Command::Model { .. } => None,
    }
    .expect("`ag-sync serve` is the serve command")
}

/// Parses `ag-sync model fetch` with `arguments`.
fn fetch(arguments: &[&str]) -> Result<Fetch, clap::Error> {
    let mut line = vec!["ag-sync", "model", "fetch"];
    line.extend_from_slice(arguments);
    let command = Cli::try_parse_from(line)?.command;

    Ok(match command {
        Command::Model {
            command: ModelCommand::Fetch(fetch),
        } => Some(fetch),
        Command::Serve(_) => None,
    }
    .expect("`ag-sync model fetch` is the fetch command"))
}

/// Returns the help `line` asks for.
fn help(line: &[&str]) -> String {
    Cli::try_parse_from(line)
        .err()
        .map_or_default(|error| error.to_string())
}

/// Installs the TLS provider the remote providers' HTTP clients need.
fn tls() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[test]
fn serve_defaults_to_loopback_the_local_model_and_a_four_hour_stale_threshold() {
    // Arrange
    let serve = serve(&["--in-memory"]);

    // Act
    let settings = serve.settings().expect("defaults are valid");

    // Assert
    assert_eq!(settings.listen.to_string(), "127.0.0.1:8788");
    assert_eq!(settings.stale_after_ms, 14_400_000);
    assert!(matches!(settings.store, StoreChoice::InMemory));
    assert!(
        matches!(settings.embedding, EmbeddingChoice::Local(ref directory) if directory == Path::new("models"))
    );
}

#[test]
fn each_store_is_chosen_by_its_own_flag() {
    // Arrange
    let postgres = serve(&["--database-url", "postgres://u:p@localhost/db"]);
    let sqlite = serve(&["--sqlite", "sync.db"]);
    let memory = serve(&["--in-memory"]);

    // Act
    let chosen =
        [&postgres, &sqlite, &memory].map(|serve| serve.settings().map(|settings| settings.store));

    // Assert
    assert!(matches!(chosen[0], Ok(StoreChoice::Postgres(_))));
    assert!(matches!(&chosen[1], Ok(StoreChoice::Sqlite(file)) if file == Path::new("sync.db")));
    assert!(matches!(chosen[2], Ok(StoreChoice::InMemory)));
}

#[test]
fn no_store_or_several_stores_are_refused_naming_the_settings() {
    // Arrange
    let none = serve(&[]);
    let two = serve(&["--sqlite", "sync.db", "--in-memory"]);
    let three = serve(&[
        "--database-url",
        "postgres://u:p@localhost/db",
        "--sqlite",
        "sync.db",
        "--in-memory",
    ]);
    let database_and_file = serve(&[
        "--database-url",
        "postgres://u:p@localhost/db",
        "--sqlite",
        "sync.db",
    ]);

    // Act
    let errors = [&none, &two, &three, &database_and_file]
        .map(|serve| serve.settings().err().map(|error| error.to_string()));

    // Assert
    assert_eq!(errors[0], Some(InvalidStore::Missing.to_string()));
    for several in &errors[1..] {
        assert_eq!(several, &Some(InvalidStore::Several.to_string()));
    }
    assert!(InvalidStore::Missing.to_string().contains("SYNC_SQLITE"));
}

#[test]
fn the_embedding_model_defaults_to_local_and_takes_the_other_plain_values() {
    // Arrange
    let local = serve(&["--in-memory", "--model-dir", "files/model"]);
    let fake = serve(&["--in-memory", "--embedding-model", "fake"]);
    let off = serve(&["--in-memory", "--embedding-model", "off"]);

    // Act
    let chosen =
        [&local, &fake, &off].map(|serve| serve.settings().map(|settings| settings.embedding));

    // Assert
    assert!(
        matches!(&chosen[0], Ok(EmbeddingChoice::Local(directory)) if directory == &PathBuf::from("files/model"))
    );
    assert!(matches!(chosen[1], Ok(EmbeddingChoice::Fake)));
    assert!(matches!(chosen[2], Ok(EmbeddingChoice::Off)));
}

#[test]
fn an_openai_model_needs_its_key_and_is_stored_under_its_provider_and_name() {
    // Arrange
    tls();
    let keyless = serve(&[
        "--in-memory",
        "--embedding-model",
        "openai/text-embedding-3-small",
    ]);
    let keyed = serve(&[
        "--in-memory",
        "--embedding-model",
        "openai/text-embedding-3-small",
        "--embedding-api-key",
        KEY,
        "--embedding-dimensions",
        "256",
    ]);
    let other_server = serve(&[
        "--in-memory",
        "--embedding-model",
        "openai/text-embedding-3-small",
        "--embedding-api-key",
        KEY,
        "--embedding-base-url",
        "https://embeddings.example.invalid/v1/",
    ]);

    // Act
    let missing = keyless.settings().err().map(|error| error.to_string());
    let chosen =
        [&keyed, &other_server].map(|serve| serve.settings().map(|settings| settings.embedding));

    // Assert
    assert_eq!(missing, Some(InvalidEmbedding::MissingKey.to_string()));
    for choice in chosen {
        assert!(
            matches!(&choice, Ok(EmbeddingChoice::Provider(provider)) if provider
                .model()
                .stable_id()
                .starts_with("openai/text-embedding-3-small@")),
            "an openai model with its key builds"
        );
    }
}

#[test]
fn an_openai_compatible_model_needs_its_server_and_the_sizes_of_its_vectors() {
    // Arrange
    tls();
    let base = [
        "--in-memory",
        "--embedding-model",
        "openai-compatible/nomic",
    ];
    let with = |extra: &[&str]| {
        let mut arguments = base.to_vec();
        arguments.extend_from_slice(extra);

        serve(&arguments)
            .settings()
            .err()
            .map(|error| error.to_string())
    };

    // Act
    let no_url = with(&[]);
    let no_dimensions = with(&["--embedding-base-url", "http://127.0.0.1:11434/v1"]);
    let no_tokens = with(&[
        "--embedding-base-url",
        "http://127.0.0.1:11434/v1",
        "--embedding-dimensions",
        "768",
    ]);
    let complete = serve(&[
        "--in-memory",
        "--embedding-model",
        "openai-compatible/nomic",
        "--embedding-base-url",
        "http://127.0.0.1:11434/v1",
        "--embedding-dimensions",
        "768",
        "--embedding-max-input-tokens",
        "2048",
    ])
    .settings();

    // Assert
    assert_eq!(no_url, Some(InvalidEmbedding::MissingBaseUrl.to_string()));
    assert_eq!(
        no_dimensions,
        Some(InvalidEmbedding::MissingDimensions.to_string())
    );
    assert_eq!(
        no_tokens,
        Some(InvalidEmbedding::MissingMaxInputTokens.to_string())
    );
    assert!(
        matches!(complete.map(|settings| settings.embedding), Ok(EmbeddingChoice::Provider(provider)) if provider.model().stable_id().starts_with("openai-compatible/nomic@"))
    );
}

#[test]
fn an_embedding_model_that_cannot_be_built_is_refused_without_the_key() {
    // Arrange
    tls();
    let empty_model = serve(&["--in-memory", "--embedding-model", ""]);
    let empty_key = serve(&["--in-memory", "--embedding-api-key", ""]);
    let unknown_name = serve(&["--in-memory", "--embedding-model", "somewhere/else"]);
    let refused = serve(&[
        "--in-memory",
        "--embedding-model",
        "openai/not-a-listed-model",
        "--embedding-api-key",
        KEY,
    ]);
    let refused_compatible = serve(&[
        "--in-memory",
        "--embedding-model",
        "openai-compatible/white space",
        "--embedding-base-url",
        "http://127.0.0.1:11434/v1",
        "--embedding-dimensions",
        "8",
        "--embedding-max-input-tokens",
        "8",
    ]);

    // Act
    let errors = [
        &empty_model,
        &empty_key,
        &unknown_name,
        &refused,
        &refused_compatible,
    ]
    .map(|serve| serve.settings().err().map(|error| error.to_string()));

    // Assert
    assert_eq!(errors[0], Some(InvalidEmbedding::EmptyModel.to_string()));
    assert_eq!(errors[1], Some(InvalidEmbedding::EmptyKey.to_string()));
    assert_eq!(errors[2], Some(InvalidEmbedding::Unknown.to_string()));
    for refused in &errors[3..] {
        let message = refused.clone().unwrap_or_default();
        assert!(
            message.starts_with("the embedding model cannot be built: "),
            "{message}"
        );
        assert!(!message.contains(KEY), "{message}");
    }
}

#[test]
fn values_out_of_range_are_refused_by_the_command_line() {
    // Arrange
    let lines: [&[&str]; 3] = [
        &["ag-sync", "serve", "--stale-after", "0"],
        &["ag-sync", "serve", "--listen", "not-an-address"],
        &["ag-sync", "serve", "--embedding-dimensions", "0"],
    ];

    // Act
    let refused = lines.map(|line| Cli::try_parse_from(line).is_err());

    // Assert
    assert_eq!(refused, [true; 3]);
}

#[test]
fn fetch_defaults_to_the_models_home_and_the_model_directory() {
    // Arrange
    let defaults = fetch(&[]).expect("defaults parse");
    let mirror = fetch(&[
        "--source",
        "https://mirror.example.invalid/",
        "--model-dir",
        "m",
    ])
    .expect("a mirror parses");

    // Assert
    assert_eq!(defaults.files.directory, PathBuf::from("models"));
    assert_eq!(defaults.source, "https://huggingface.co");
    assert_eq!(mirror.source, "https://mirror.example.invalid/");
}

#[test]
fn a_base_url_is_an_http_url_without_credentials_query_or_fragment() {
    // Arrange
    tls();
    let with = |url: &str, key: Option<&str>| {
        let mut arguments = vec![
            "--in-memory",
            "--embedding-model",
            "openai-compatible/nomic",
            "--embedding-base-url",
            url,
            "--embedding-dimensions",
            "8",
            "--embedding-max-input-tokens",
            "8",
        ];
        if let Some(key) = key {
            arguments.extend(["--embedding-api-key", key]);
        }

        serve(&arguments)
            .settings()
            .err()
            .map(|error| error.to_string())
    };
    let rejected = [
        "api.example.com",
        "ftp://api.example.com/v1",
        "https://user:pass@api.example.com/v1",
        "https://api.example.com/v1?key=1",
        "https://api.example.com/v1#frag",
        "https://",
        "",
    ];

    // Act
    let refusals = rejected.map(|url| with(url, None));
    let accepted = [
        with("https://api.example.com/v1", Some(KEY)),
        with("http://127.0.0.1:8080/v1/", Some(KEY)),
        with("http://lan-host.example.invalid:11434/v1", None),
    ];
    let cleartext = with("http://lan-host.example.invalid:11434/v1", Some(KEY));

    // Assert
    for refusal in refusals {
        assert_eq!(refusal, Some(InvalidEmbedding::BaseUrl.to_string()));
    }
    assert_eq!(accepted, [None, None, None]);
    assert_eq!(cleartext, Some(InvalidEmbedding::CleartextKey.to_string()));
}

#[test]
fn every_flag_documents_its_environment_variable_in_the_help() {
    // Arrange
    let serve_help = help(&["ag-sync", "serve", "--help"]);
    let fetch_help = help(&["ag-sync", "model", "fetch", "--help"]);

    // Assert
    for variable in [
        "SYNC_LISTEN",
        "SYNC_DATABASE_URL",
        "SYNC_SQLITE",
        "SYNC_IN_MEMORY",
        "SYNC_STALE_AFTER",
        "SYNC_EMBEDDING_MODEL",
        "SYNC_EMBEDDING_API_KEY",
        "SYNC_EMBEDDING_BASE_URL",
        "SYNC_EMBEDDING_DIMENSIONS",
        "SYNC_EMBEDDING_MAX_INPUT_TOKENS",
        "SYNC_MODEL_DIR",
    ] {
        assert!(serve_help.contains(variable), "{variable}: {serve_help}");
    }
    for variable in ["SYNC_MODEL_DIR", "SYNC_MODEL_SOURCE"] {
        assert!(fetch_help.contains(variable), "{variable}: {fetch_help}");
    }
}
