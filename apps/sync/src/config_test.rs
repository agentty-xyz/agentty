#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ag_sync::planner::model::ReasoningEffort;
use clap::Parser;
use tempfile::TempDir;

use crate::config::{
    Cli, Command, DecisionCommand, Fetch, IdeaCommand, InvalidEmbedding, InvalidPlanner,
    InvalidStore, MemberCommand, ModelCommand, ProjectCommand, ProjectMemberCommand, ReviewCommand,
    RuleCommand, Serve, Storage, TokenCommand,
};
use crate::serve::{EmbeddingChoice, StoreChoice};

/// The model refused by an unknown name, which every remote test shares.
const KEY: &str = "test-key-not-a-secret";

/// Parses `sync-server serve` with `arguments`.
fn serve(arguments: &[&str]) -> Serve {
    let mut line = vec!["sync-server", "serve"];
    line.extend_from_slice(arguments);
    let command = Cli::try_parse_from(line)
        .expect("`sync-server serve` parses")
        .command;

    match command {
        Command::Serve(serve) => Some(*serve),
        _ => None,
    }
    .expect("`sync-server serve` is the serve command")
}

/// Parses `sync-server model fetch` with `arguments`.
fn fetch(arguments: &[&str]) -> Result<Fetch, clap::Error> {
    let mut line = vec!["sync-server", "model", "fetch"];
    line.extend_from_slice(arguments);
    let command = Cli::try_parse_from(line)?.command;

    Ok(match command {
        Command::Model {
            command: ModelCommand::Fetch(fetch),
        } => Some(fetch),
        _ => None,
    }
    .expect("`sync-server model fetch` is the fetch command"))
}

/// Parses `sync-server` with `line` into the command it names.
fn command(line: &[&str]) -> Command {
    let mut arguments = vec!["sync-server"];
    arguments.extend_from_slice(line);

    Cli::try_parse_from(arguments)
        .expect("the command line parses")
        .command
}

/// Returns the storage a `member` or `token` command line names.
fn storage(line: &[&str]) -> Storage {
    match command(line) {
        Command::Member { storage, .. }
        | Command::Token { storage, .. }
        | Command::Project { storage, .. }
        | Command::Idea { storage, .. }
        | Command::Review { storage, .. }
        | Command::Decision { storage, .. } => Some(storage),
        _ => None,
    }
    .expect("a command that keeps something")
}

/// Returns the help `line` asks for.
fn help(line: &[&str]) -> String {
    Cli::try_parse_from(line)
        .err()
        .map_or_default(|error| error.to_string())
}

/// Installs the TLS provider the remote providers' HTTP clients need.
fn tls() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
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
fn agents_create_projects_only_when_the_flag_is_given() {
    // Arrange
    let default = serve(&["--in-memory"]);
    let flagged = serve(&["--in-memory", "--agents-create-projects"]);

    // Act
    let allowed = [&default, &flagged].map(|serve| {
        serve
            .settings()
            .map(|settings| settings.agents_create_projects)
            .ok()
    });

    // Assert
    assert_eq!(allowed, [Some(false), Some(true)]);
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
        &["sync-server", "serve", "--stale-after", "0"],
        &["sync-server", "serve", "--listen", "not-an-address"],
        &["sync-server", "serve", "--embedding-dimensions", "0"],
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
        " https://api.example.com/v1",
        "https://api.example.com/v1\n",
        "https:api.example.com/v1",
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
fn the_planner_base_url_help_names_the_provider_that_needs_it_and_the_default() {
    // Arrange
    let serve_help = help(&["sync-server", "serve", "--help"]);
    let flat_help = serve_help.split_whitespace().collect::<Vec<_>>().join(" ");

    // Assert
    assert!(
        flat_help.contains(
            "Only `qwen` needs it, since it has no endpoint of its own; `openai-compatible` \
             defaults to Ollama's `http://127.0.0.1:11434/v1`."
        ),
        "{serve_help}"
    );
}

#[test]
fn every_flag_documents_its_environment_variable_in_the_help() {
    // Arrange
    let serve_help = help(&["sync-server", "serve", "--help"]);
    let fetch_help = help(&["sync-server", "model", "fetch", "--help"]);

    // Assert
    for variable in [
        "SYNC_LISTEN",
        "SYNC_DATABASE_URL",
        "SYNC_SQLITE",
        "SYNC_IN_MEMORY",
        "SYNC_STALE_AFTER",
        "SYNC_AGENTS_CREATE_PROJECTS",
        "SYNC_EMBEDDING_MODEL",
        "SYNC_EMBEDDING_API_KEY",
        "SYNC_EMBEDDING_BASE_URL",
        "SYNC_EMBEDDING_DIMENSIONS",
        "SYNC_EMBEDDING_MAX_INPUT_TOKENS",
        "SYNC_PLANNER_MODEL",
        "SYNC_PLANNER_API_KEY",
        "SYNC_PLANNER_BASE_URL",
        "SYNC_PLANNER_COST_LIMIT",
        "SYNC_PLANNER_MAX_TURNS",
        "SYNC_PLANNER_CONTEXT_TOKENS",
        "SYNC_PLANNER_TIME_LIMIT",
        "SYNC_PLANNER_CHECKOUTS",
        "SYNC_MODEL_DIR",
    ] {
        assert!(serve_help.contains(variable), "{variable}: {serve_help}");
    }
    for variable in ["SYNC_MODEL_DIR", "SYNC_MODEL_SOURCE"] {
        assert!(fetch_help.contains(variable), "{variable}: {fetch_help}");
    }
}

#[test]
fn member_and_token_commands_parse_their_arguments() {
    // Arrange
    let lines: [&[&str]; 6] = [
        &["member", "add", "alice"],
        &["member", "list"],
        &["member", "remove", "alice"],
        &["token", "create", "alice", "--name", "laptop"],
        &["token", "list", "alice"],
        &["token", "revoke", "alice", "tok_1"],
    ];

    // Act
    let commands = lines.map(command);

    // Assert
    assert!(matches!(
        &commands[0],
        Command::Member { command: MemberCommand::Add { login }, .. } if login == "alice"
    ));
    assert!(matches!(
        commands[1],
        Command::Member {
            command: MemberCommand::List,
            ..
        }
    ));
    assert!(matches!(
        &commands[2],
        Command::Member { command: MemberCommand::Remove { login }, .. } if login == "alice"
    ));
    assert!(matches!(
        &commands[3],
        Command::Token { command: TokenCommand::Create { login, name }, .. }
            if login == "alice" && name == "laptop"
    ));
    assert!(matches!(
        &commands[4],
        Command::Token { command: TokenCommand::List { login }, .. } if login == "alice"
    ));
    assert!(matches!(
        &commands[5],
        Command::Token { command: TokenCommand::Revoke { login, id }, .. }
            if login == "alice" && id == "tok_1"
    ));
}

#[test]
fn a_token_is_named_token_unless_the_command_says_otherwise() {
    // Arrange
    let line = ["token", "create", "alice"];

    // Act
    let command = command(&line);

    // Assert
    assert!(matches!(
        command,
        Command::Token { command: TokenCommand::Create { name, .. }, .. } if name == "token"
    ));
}

#[test]
fn a_member_command_takes_the_store_flags_before_or_after_its_words() {
    // Arrange
    let before = storage(&["member", "--sqlite", "sync.db", "list"]);
    let after = storage(&[
        "token",
        "list",
        "alice",
        "--database-url",
        "postgres://h/db",
    ]);

    // Act
    let chosen = [before.persistent(), after.persistent()];

    // Assert
    assert!(matches!(&chosen[0], Ok(StoreChoice::Sqlite(file)) if file == Path::new("sync.db")));
    assert!(matches!(chosen[1], Ok(StoreChoice::Postgres(_))));
}

#[test]
fn a_member_command_needs_exactly_one_persistent_store() {
    // Arrange
    let none = storage(&["member", "list"]);
    let both = storage(&[
        "member",
        "list",
        "--sqlite",
        "sync.db",
        "--database-url",
        "postgres://h/db",
    ]);

    // Act
    let errors = [none.persistent().err(), both.persistent().err()];

    // Assert
    assert_eq!(errors[0], Some(InvalidStore::Unnamed));
    assert_eq!(errors[1], Some(InvalidStore::Several));
    assert!(InvalidStore::Unnamed.to_string().contains("SYNC_SQLITE"));
}

#[test]
fn the_planner_is_off_without_a_model_and_its_key() {
    // Arrange
    let serve = serve(&["--in-memory"]);

    // Act
    let settings = serve.settings().expect("defaults are valid");

    // Assert
    assert!(settings.planner.is_none());
}

#[test]
fn a_planner_model_and_key_start_the_planner_with_the_default_limits() {
    // Arrange
    let serve = serve(&[
        "--in-memory",
        "--planner-model",
        "openai/example-model",
        "--planner-api-key",
        KEY,
    ]);

    // Act
    let planner = serve
        .settings()
        .expect("a model and a key are valid")
        .planner
        .expect("the planner is on");

    // Assert
    assert_eq!(planner.choice.to_string(), "openai/example-model");
    assert_eq!(planner.base_url, None);
    assert_eq!(planner.limits.cost_micro_usd, 500_000);
    assert_eq!(planner.limits.max_model_turns.get(), 24);
    assert_eq!(planner.limits.context_tokens.get(), 128_000);
    assert_eq!(planner.limits.wall_time.as_secs(), 300);
}

#[test]
fn each_planner_limit_and_the_base_url_have_a_flag() {
    // Arrange
    let serve = serve(&[
        "--in-memory",
        "--planner-model",
        "openai-compatible/example-model",
        "--planner-api-key",
        KEY,
        "--planner-base-url",
        "https://planner.example.invalid/v1/",
        "--planner-cost-limit",
        "1000",
        "--planner-max-turns",
        "5",
        "--planner-context-tokens",
        "32000",
        "--planner-time-limit",
        "60",
    ]);

    // Act
    let planner = serve
        .settings()
        .expect("the flags are valid")
        .planner
        .expect("the planner is on");

    // Assert
    assert_eq!(
        planner.base_url.as_deref(),
        Some("https://planner.example.invalid/v1")
    );
    assert_eq!(planner.limits.cost_micro_usd, 1_000);
    assert_eq!(planner.limits.max_model_turns.get(), 5);
    assert_eq!(planner.limits.context_tokens.get(), 32_000);
    assert_eq!(planner.limits.wall_time.as_secs(), 60);
}

#[test]
fn a_planner_limit_out_of_range_is_a_usage_error_naming_the_flag() {
    // Arrange
    let lines = [
        ["--planner-cost-limit", "0"],
        ["--planner-max-turns", "0"],
        ["--planner-context-tokens", "100"],
        ["--planner-time-limit", "0"],
    ];

    for [flag, value] in lines {
        // Act
        let refused = Cli::try_parse_from(["sync-server", "serve", "--in-memory", flag, value]);

        // Assert
        assert!(
            refused
                .err()
                .is_some_and(|error| error.to_string().contains(flag)),
            "{flag}"
        );
    }
}

#[test]
fn a_half_configured_or_invalid_planner_is_refused_without_naming_any_value() {
    // Arrange
    let model = ["--planner-model", "openai/example-model"];
    let key = ["--planner-api-key", KEY];
    let cases: [(Vec<&str>, InvalidPlanner); 9] = [
        (model.to_vec(), InvalidPlanner::MissingKey),
        (
            vec![
                "--planner-model",
                "openai-compatible/example-model",
                "--planner-api-key",
                "",
            ],
            InvalidPlanner::EmptyKey,
        ),
        (key.to_vec(), InvalidPlanner::MissingModel),
        (
            vec!["--planner-model", "", "--planner-api-key", KEY],
            InvalidPlanner::EmptyModel,
        ),
        (
            vec![
                "--planner-model",
                "openai/example-model",
                "--planner-api-key",
                "",
            ],
            InvalidPlanner::EmptyKey,
        ),
        (
            vec![
                "--planner-model",
                "openai/example-model",
                "--planner-api-key",
                KEY,
                "--planner-base-url",
                "https://sync:secret@planner.example.invalid/v1",
            ],
            InvalidPlanner::BaseUrl,
        ),
        (
            vec![
                "--planner-model",
                "openai/example-model",
                "--planner-api-key",
                KEY,
                "--planner-base-url",
                "http://planner.example.invalid/v1",
            ],
            InvalidPlanner::CleartextKey,
        ),
        (
            vec!["--planner-model", "example-model", "--planner-api-key", KEY],
            InvalidPlanner::Model(
                "example-model"
                    .parse::<ag_sync::planner::choice::ModelChoice>()
                    .expect_err("no provider"),
            ),
        ),
        (
            vec![
                "--planner-model",
                "nowhere/example-model",
                "--planner-api-key",
                KEY,
            ],
            InvalidPlanner::Model(
                "nowhere/example-model"
                    .parse::<ag_sync::planner::choice::ModelChoice>()
                    .expect_err("unknown provider"),
            ),
        ),
    ];

    for (flags, expected) in cases {
        // Act
        let mut line = vec!["--in-memory"];
        line.extend(flags);
        let error = serve(&line).settings().err().map(|error| error.to_string());

        // Assert
        assert_eq!(error, Some(expected.to_string()), "{expected:?}");
        assert!(!expected.to_string().contains(KEY));
        assert!(!expected.to_string().contains("secret"));
    }
}

#[test]
fn an_openai_compatible_planner_needs_no_key_and_may_use_plain_http_without_one() {
    // Arrange
    let keyless = serve(&[
        "--in-memory",
        "--planner-model",
        "openai-compatible/example-model",
        "--planner-base-url",
        "http://lan-host.example.invalid:11434/v1",
    ]);
    let default_endpoint = serve(&[
        "--in-memory",
        "--planner-model",
        "openai-compatible/example-model",
    ]);

    // Act
    let keyless = keyless.settings().expect("a local server needs no key");
    let default_endpoint = default_endpoint
        .settings()
        .expect("a local server needs no key");

    // Assert
    let planner = keyless.planner.expect("the planner is on");
    assert!(planner.api_key.is_none());
    assert_eq!(
        planner.base_url.as_deref(),
        Some("http://lan-host.example.invalid:11434/v1")
    );
    assert!(
        default_endpoint
            .planner
            .is_some_and(|planner| planner.api_key.is_none())
    );
}

#[test]
fn a_planner_asks_for_the_effort_it_is_given_and_refuses_an_unknown_one() {
    // Arrange
    let model = ["--in-memory", "--planner-model", "openai-compatible/m"];
    let mut cases = vec![(None, None)];
    for effort in ["low", "medium", "high", "xhigh", "max"] {
        cases.push((Some(effort), Some(effort)));
    }

    for (flag, expected) in cases {
        // Act
        let mut line = model.to_vec();
        if let Some(effort) = flag {
            line.extend(["--planner-effort", effort]);
        }
        let planner = serve(&line)
            .settings()
            .expect("an effort is valid")
            .planner
            .expect("the planner is on");

        // Assert
        assert_eq!(planner.effort.map(ReasoningEffort::as_str), expected);
    }
    let mut line = vec!["sync-server", "serve"];
    line.extend(model);
    line.extend(["--planner-effort", "extreme"]);
    let refused = Cli::try_parse_from(line)
        .err()
        .map(|error| error.to_string());
    assert!(refused.is_some_and(|text| text.contains("--planner-effort")
        && text.contains("expected low, medium, high, xhigh, or max")));
}

#[test]
fn a_loopback_planner_may_be_reached_over_plain_http() {
    // Arrange
    let serve = serve(&[
        "--in-memory",
        "--planner-model",
        "openai-compatible/example-model",
        "--planner-api-key",
        KEY,
        "--planner-base-url",
        "http://127.0.0.1:11434/v1",
    ]);

    // Act
    let planner = serve.settings().expect("loopback is allowed").planner;

    // Assert
    assert_eq!(
        planner.and_then(|planner| planner.base_url).as_deref(),
        Some("http://127.0.0.1:11434/v1")
    );
}

/// The flags that start a planner, which the checkout tests add to.
const PLANNER: [&str; 6] = [
    "--in-memory",
    "--planner-model",
    "openai/example-model",
    "--planner-api-key",
    KEY,
    "--planner-checkout",
];

/// Returns the settings error of a planner started with the checkout `entry`.
fn checkout_refusal(entry: &str) -> Option<String> {
    let mut line = PLANNER.to_vec();
    line.push(entry);

    serve(&line).settings().err().map(|error| error.to_string())
}

#[test]
fn a_planner_reads_no_checkout_unless_one_is_set() {
    // Arrange
    let serve = serve(&[
        "--in-memory",
        "--planner-model",
        "openai/example-model",
        "--planner-api-key",
        KEY,
    ]);

    // Act
    let planner = serve
        .settings()
        .expect("a planner without checkouts is valid")
        .planner
        .expect("the planner is on");

    // Assert
    assert_eq!(planner.checkouts, Vec::<(String, PathBuf)>::new());
}

#[test]
fn each_checkout_flag_and_each_comma_separated_pair_names_a_directory_in_order() {
    // Arrange
    let app = TempDir::new().expect("a directory");
    let docs = TempDir::new().expect("a directory");
    let tools = TempDir::new().expect("a directory");
    let (app, docs, tools) = (app.path(), docs.path(), tools.path());
    let pairs = format!("Acme/App={},acme/docs={}", app.display(), docs.display());
    let single = format!("acme/tools={}", tools.display());
    let mut line = PLANNER.to_vec();
    line.extend([pairs.as_str(), "--planner-checkout", single.as_str()]);

    // Act
    let planner = serve(&line)
        .settings()
        .expect("readable directories are valid")
        .planner
        .expect("the planner is on");

    // Assert
    assert_eq!(
        planner.checkouts,
        [
            ("Acme/App".to_owned(), app.to_path_buf()),
            ("acme/docs".to_owned(), docs.to_path_buf()),
            ("acme/tools".to_owned(), tools.to_path_buf()),
        ]
    );
}

#[test]
fn a_checkout_entry_that_is_not_a_repository_and_a_directory_is_refused_unquoted() {
    // Arrange
    let entries = [
        "acme/app",
        "acme/app=",
        "=/srv/checkouts/app",
        "app=/srv/checkouts/app",
        "acme/app/extra=/srv/checkouts/app",
        "../acme=/srv/checkouts/app",
        "",
    ];

    for entry in entries {
        // Act
        let error = checkout_refusal(entry);

        // Assert
        assert_eq!(
            error,
            Some(InvalidPlanner::CheckoutEntry.to_string()),
            "{entry}"
        );
    }
}

#[test]
fn a_repository_listed_twice_in_any_letter_case_is_refused_by_name() {
    // Arrange
    let directory = TempDir::new().expect("a directory");
    let path = directory.path().display();
    let pairs = format!("acme/app={path},ACME/App={path}");

    // Act
    let error = checkout_refusal(&pairs);

    // Assert
    assert_eq!(
        error,
        Some(InvalidPlanner::CheckoutRepeated("ACME/App".to_owned()).to_string())
    );
    assert_eq!(
        error.as_deref(),
        Some("SYNC_PLANNER_CHECKOUTS lists ACME/App more than once")
    );
}

#[test]
fn a_missing_or_unlistable_directory_is_refused_naming_the_setting_and_the_repository_only() {
    // Arrange
    let directory = TempDir::new().expect("a directory");
    let missing = directory.path().join("secret-missing-place");
    let file = directory.path().join("secret-file.txt");
    std::fs::write(&file, "secret contents").expect("a file");

    for path in [&missing, &file] {
        // Act
        let error = checkout_refusal(&format!("acme/app={}", path.display()));

        // Assert
        let error = error.expect("the directory is refused");
        assert_eq!(
            error,
            "SYNC_PLANNER_CHECKOUTS: the directory of acme/app does not exist or cannot be read"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_directory_whose_entries_cannot_be_listed_is_refused() {
    // Arrange
    let directory = TempDir::new().expect("a directory");
    let locked = directory.path().join("locked");
    std::fs::create_dir(&locked).expect("a directory");
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000))
        .expect("permissions change");
    // A process that may read anything lists it, and then it is accepted.
    let listable = std::fs::read_dir(&locked).is_ok();

    // Act
    let error = checkout_refusal(&format!("acme/app={}", locked.display()));
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700))
        .expect("permissions change back");

    // Assert
    assert_eq!(
        error,
        (!listable).then(|| InvalidPlanner::CheckoutDirectory("acme/app".to_owned()).to_string())
    );
}

#[test]
fn checkouts_without_a_planner_are_refused() {
    // Arrange
    let directory = TempDir::new().expect("a directory");
    let entry = format!("acme/app={}", directory.path().display());

    // Act
    let error = serve(&["--in-memory", "--planner-checkout", &entry])
        .settings()
        .err()
        .map(|error| error.to_string());

    // Assert
    assert_eq!(
        error,
        Some(InvalidPlanner::CheckoutsWithoutPlanner.to_string())
    );
}

#[test]
fn project_commands_parse_their_arguments() {
    // Arrange
    let lines: [&[&str]; 10] = [
        &[
            "project",
            "create",
            "acme",
            "--name",
            "Acme",
            "--owner",
            "alice",
            "--repository",
            "acme/app",
            "--repository",
            "acme/docs",
        ],
        &["project", "list"],
        &["project", "show", "acme"],
        &[
            "project",
            "repositories",
            "acme",
            "--add",
            "acme/site",
            "--remove",
            "acme/app",
        ],
        &["project", "member", "add", "acme", "bob"],
        &["project", "member", "list", "acme"],
        &["project", "member", "remove", "acme", "bob"],
        &["project", "show", "acme", "--json"],
        &["project", "agents-decide", "acme", "on"],
        &["project", "agents-decide", "acme", "off"],
    ];

    // Act
    let commands = lines.map(command);

    // Assert
    assert!(matches!(
        &commands[0],
        Command::Project { command: ProjectCommand::Create { key, name, owner, repositories }, output, .. }
            if key == "acme" && name == "Acme" && owner == "alice" && !output.json
                && repositories == &["acme/app", "acme/docs"]
    ));
    assert!(matches!(
        commands[1],
        Command::Project {
            command: ProjectCommand::List,
            ..
        }
    ));
    assert!(matches!(
        &commands[2],
        Command::Project { command: ProjectCommand::Show { key }, .. } if key == "acme"
    ));
    assert!(matches!(
        &commands[3],
        Command::Project { command: ProjectCommand::Repositories { key, add, remove }, .. }
            if key == "acme" && add == &["acme/site"] && remove == &["acme/app"]
    ));
    assert!(matches!(
        &commands[4],
        Command::Project { command: ProjectCommand::Member { command: ProjectMemberCommand::Add { key, login } }, .. }
            if key == "acme" && login == "bob"
    ));
    assert!(matches!(
        &commands[5],
        Command::Project { command: ProjectCommand::Member { command: ProjectMemberCommand::List { key } }, .. }
            if key == "acme"
    ));
    assert!(matches!(
        &commands[6],
        Command::Project { command: ProjectCommand::Member { command: ProjectMemberCommand::Remove { key, login } }, .. }
            if key == "acme" && login == "bob"
    ));
    assert!(matches!(&commands[7], Command::Project { output, .. } if output.json));
    assert!(matches!(
        &commands[8],
        Command::Project { command: ProjectCommand::AgentsDecide { key, on: true }, .. }
            if key == "acme"
    ));
    assert!(matches!(
        &commands[9],
        Command::Project { command: ProjectCommand::AgentsDecide { key, on: false }, .. }
            if key == "acme"
    ));
}

#[test]
fn whether_agents_decide_is_on_or_off_and_nothing_else() {
    // Act
    let refused = Cli::try_parse_from(["sync-server", "project", "agents-decide", "acme", "yes"]);

    // Assert
    assert!(
        refused
            .err()
            .is_some_and(|error| error.to_string().contains("must be on or off"))
    );
}

#[test]
fn idea_and_decision_commands_parse_their_arguments() {
    // Arrange
    let lines: [&[&str]; 8] = [
        &["idea", "list", "acme"],
        &["idea", "show", "acme", "idea_1"],
        &["idea", "accept", "acme", "idea_1"],
        &["idea", "reject", "acme", "idea_1", "--reason", "Later"],
        &["idea", "reject", "acme", "idea_1"],
        &["decision", "list", "acme"],
        &["decision", "set", "acme", "merge", "Merge green"],
        &["decision", "revoke", "acme", "merge"],
    ];

    // Act
    let commands = lines.map(command);

    // Assert
    assert!(matches!(
        &commands[0],
        Command::Idea { command: IdeaCommand::List { project }, .. } if project == "acme"
    ));
    assert!(matches!(
        &commands[1],
        Command::Idea { command: IdeaCommand::Show { project, id }, .. }
            if project == "acme" && id == "idea_1"
    ));
    assert!(matches!(
        &commands[2],
        Command::Idea { command: IdeaCommand::Accept { project, id }, .. }
            if project == "acme" && id == "idea_1"
    ));
    assert!(matches!(
        &commands[3],
        Command::Idea { command: IdeaCommand::Reject { reason, .. }, .. } if reason == "Later"
    ));
    assert!(matches!(
        &commands[4],
        Command::Idea { command: IdeaCommand::Reject { reason, .. }, .. } if reason.is_empty()
    ));
    assert!(matches!(
        &commands[5],
        Command::Decision { command: DecisionCommand::List { project }, .. } if project == "acme"
    ));
    assert!(matches!(
        &commands[6],
        Command::Decision { command: DecisionCommand::Set { project, topic, text }, .. }
            if project == "acme" && topic == "merge" && text == "Merge green"
    ));
    assert!(matches!(
        &commands[7],
        Command::Decision { command: DecisionCommand::Revoke { project, topic }, .. }
            if project == "acme" && topic == "merge"
    ));
}

#[test]
fn rule_commands_parse_their_arguments() {
    // Arrange
    let lines: [&[&str]; 6] = [
        &["decision", "recorded", "acme"],
        &["decision", "rule", "list", "acme"],
        &[
            "decision",
            "rule",
            "approve",
            "acme",
            "Which store?",
            "SQLite",
        ],
        &[
            "decision",
            "rule",
            "approve",
            "acme",
            "Which store?",
            "SQLite",
            "--source",
            "7",
        ],
        &[
            "decision",
            "rule",
            "replace",
            "acme",
            "9",
            "Which store?",
            "Files",
            "--json",
        ],
        &["decision", "rule", "revoke", "acme", "9"],
    ];

    // Act
    let [recorded, list, approve, sourced, replace, revoke] =
        lines.map(|line| match command(line) {
            Command::Decision {
                command, output, ..
            } => (command, output.json),
            _ => unreachable!("a decision command"),
        });

    // Assert
    assert!(matches!(
        recorded.0,
        DecisionCommand::Recorded { project } if project == "acme"
    ));
    assert!(matches!(
        list.0,
        DecisionCommand::Rule { command: RuleCommand::List { project } } if project == "acme"
    ));
    assert!(matches!(
        approve.0,
        DecisionCommand::Rule { command: RuleCommand::Approve { project, rule } }
            if project == "acme" && rule.question == "Which store?" && rule.text == "SQLite"
                && rule.source.is_none()
    ));
    assert!(matches!(
        sourced.0,
        DecisionCommand::Rule { command: RuleCommand::Approve { rule, .. } }
            if rule.source == Some(7)
    ));
    assert!(replace.1, "`--json` follows any command");
    assert!(matches!(
        replace.0,
        DecisionCommand::Rule { command: RuleCommand::Replace { project, seq: 9, rule } }
            if project == "acme" && rule.question == "Which store?" && rule.text == "Files"
    ));
    assert!(matches!(
        revoke.0,
        DecisionCommand::Rule { command: RuleCommand::Revoke { project, seq: 9 } }
            if project == "acme"
    ));
}

#[test]
fn review_commands_parse_their_arguments() {
    // Arrange
    let lines: [&[&str]; 5] = [
        &["review", "list", "acme"],
        &["review", "set", "acme", "docs"],
        &[
            "review",
            "set",
            "acme",
            "security",
            "--enabled",
            "false",
            "--every-days",
            "7",
            "--milestone",
            "3",
            "--on-dependency-change",
            "true",
            "--scope",
            "Secrets",
            "--time-box-hours",
            "2",
        ],
        &["review", "remove", "acme", "docs"],
        &["review", "preset", "acme", "--milestone", "3"],
    ];

    // Act
    let commands = lines.map(command);

    // Assert
    assert!(matches!(
        &commands[0],
        Command::Review { command: ReviewCommand::List { project }, .. } if project == "acme"
    ));
    assert!(matches!(
        &commands[1],
        Command::Review {
            command: ReviewCommand::Set {
                lens,
                enabled: None,
                every_days: None,
                milestone: None,
                on_dependency_change: None,
                scope: None,
                time_box_hours: None,
                ..
            },
            ..
        } if lens == "docs"
    ));
    assert!(matches!(
        &commands[2],
        Command::Review {
            command: ReviewCommand::Set {
                enabled: Some(false),
                every_days: Some(7),
                milestone: Some(3),
                on_dependency_change: Some(true),
                scope: Some(scope),
                time_box_hours: Some(2),
                ..
            },
            ..
        } if scope == "Secrets"
    ));
    assert!(matches!(
        &commands[3],
        Command::Review { command: ReviewCommand::Remove { project, lens }, .. }
            if project == "acme" && lens == "docs"
    ));
    assert!(matches!(
        &commands[4],
        Command::Review {
            command: ReviewCommand::Preset { milestone: 3, .. },
            ..
        }
    ));
}

#[test]
fn a_project_command_needs_exactly_one_persistent_store() {
    // Arrange
    let both = storage(&[
        "idea",
        "list",
        "acme",
        "--sqlite",
        "a.db",
        "--database-url",
        "u",
    ]);
    let neither = storage(&["decision", "list", "acme"]);

    // Act
    let several = both.persistent();
    let unnamed = neither.persistent();

    // Assert
    assert!(matches!(several, Err(InvalidStore::Several)));
    assert!(matches!(unnamed, Err(InvalidStore::Unnamed)));
}
