//! The settings: what the flags parse to, what a review runs with, and every
//! refusal, which names the setting to fix and quotes no secret.

use std::ffi::OsStr;
use std::num::{NonZeroU32, NonZeroU64};
use std::path::PathBuf;
use std::time::Duration;

use ag_vision::github::PullRequestRef;
use ag_vision::model::InvalidModelChoice;
use ag_vision::render::HeadSha;
use ag_vision::report::Notice;
use clap::{Arg, CommandFactory, Parser};
use serde_yaml_ng::{Mapping, Value};
use tempfile::TempDir;

use super::{Cli, Command, InvalidSettings, Review, Source};
use crate::review::Limits;
use crate::test_support::{self, KEY};

/// The Agentty Vision action, whose inputs set the flags of `review`.
const ACTION: &str = include_str!("../../../actions/vision/action.yml");

/// A change to the flags, the refusal it causes, and a phrase of its
/// message.
type RefusalCase = (fn(&mut Review), InvalidSettings, &'static str);

/// The flags of a review over `tree`.
fn review(tree: &TempDir) -> Review {
    test_support::review(tree.path())
}

/// The flags of `agentty-vision review`, built, so that a switch has its
/// default too.
fn review_flags() -> Vec<Arg> {
    let mut command = Cli::command();
    command.build();
    command
        .find_subcommand("review")
        .expect("the review command")
        .get_arguments()
        .cloned()
        .collect()
}

/// The flag `--<name>` of `flags`.
fn flag<'flags>(flags: &'flags [Arg], name: &str) -> Option<&'flags Arg> {
    flags.iter().find(|flag| flag.get_long() == Some(name))
}

/// The action's inputs, and the environment and script of its review step.
fn action() -> (Mapping, Mapping, String) {
    let action: Value = serde_yaml_ng::from_str(ACTION).expect("the action's YAML");
    let inputs = action["inputs"].as_mapping().expect("inputs").clone();
    let step = action["runs"]["steps"]
        .as_sequence()
        .expect("steps")
        .iter()
        .find(|step| step["id"].as_str() == Some("review"))
        .expect("the review step");
    let environment = step["env"].as_mapping().expect("an environment").clone();
    let script = step["run"].as_str().expect("a script").to_owned();

    (inputs, environment, script)
}

/// The input that `${{ inputs.<name> }}` or `${{ inputs['<name>'] }}` reads.
fn input_name(expression: &str) -> Option<&str> {
    let reference = expression.strip_prefix("${{ inputs")?.strip_suffix(" }}")?;

    reference
        .strip_prefix('.')
        .or_else(|| reference.strip_prefix("['")?.strip_suffix("']"))
}

fn refusal(review: Review) -> InvalidSettings {
    review
        .settings()
        .err()
        .expect("the settings should be refused")
}

#[test]
fn the_command_line_is_well_formed() {
    // Act and assert
    Cli::command().debug_assert();
}

#[test]
fn flags_name_the_pull_request_the_tree_and_the_model() {
    // Act
    let cli = Cli::try_parse_from([
        "agentty-vision",
        "review",
        "--repository",
        "acme/app",
        "--pull-request",
        "7",
        "--tree",
        "checkout",
        "--model",
        "openai-compatible/example-model",
        "--approve",
        "--dry-run",
        "--actions",
        "opened,synchronize",
        "--max-diff-bytes",
        "2048",
    ])
    .expect("valid flags");

    // Assert
    let Command::Review(review) = cli.command;
    assert_eq!(review.repository.as_deref(), Some("acme/app"));
    assert_eq!(review.pull_request, NonZeroU64::new(7));
    assert_eq!(review.tree, Some(PathBuf::from("checkout")));
    assert_eq!(
        review.model.as_deref(),
        Some("openai-compatible/example-model")
    );
    assert!(review.approve);
    assert!(review.dry_run);
    assert_eq!(review.actions, ["opened", "synchronize"]);
    assert_eq!(review.max_diff_bytes, 2_048);
}

#[test]
fn an_empty_value_takes_the_default() {
    // Act
    let cli = Cli::try_parse_from([
        "agentty-vision",
        "review",
        "--reviewer",
        "",
        "--github-api-url",
        "",
        "--cost-limit",
        "",
        "--max-turns",
        "",
        "--context-tokens",
        "",
        "--max-diff-bytes",
        "",
        "--time-limit",
        "",
    ])
    .expect("valid flags");

    // Assert
    let Command::Review(review) = cli.command;
    assert_eq!(review.reviewer, "github-actions[bot]");
    assert_eq!(review.github_api_url, "https://api.github.com");
    assert_eq!(
        (
            review.cost_limit,
            review.max_turns,
            review.context_tokens,
            review.max_diff_bytes,
            review.time_limit,
        ),
        (250_000, 24, 128_000, 1_048_576, 540)
    );
}

#[test]
fn a_value_out_of_range_is_refused() {
    for (flag, value) in [
        ("--max-turns", "0"),
        ("--context-tokens", "8000"),
        ("--time-limit", "x"),
    ] {
        // Act
        let parsed = Cli::try_parse_from(["agentty-vision", "review", flag, value]);

        // Assert
        assert!(parsed.is_err(), "{flag} {value}");
    }
}

#[test]
fn a_pull_request_flag_needs_the_other() {
    // Act
    let repository_only = Cli::try_parse_from(["agentty-vision", "review", "--repository", "a/b"]);
    let number_only = Cli::try_parse_from(["agentty-vision", "review", "--pull-request", "1"]);

    // Assert
    assert!(repository_only.is_err());
    assert!(number_only.is_err());
}

#[test]
fn settings_carry_the_event_the_model_and_the_limits() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let mut review = review(&tree);
    review.actions = vec![
        " opened ".to_owned(),
        String::new(),
        "synchronize".to_owned(),
    ];
    review.notice = Some(" Prompts may train the provider's models. ".to_owned());
    review.base_url = Some("https://models.example.com/v1/".to_owned());
    review.approve = true;

    // Act
    let settings = review.settings().expect("valid settings");

    // Assert
    assert_eq!(settings.actions, ["opened", "synchronize"]);
    assert_eq!(settings.source, Source::Event(PathBuf::from("event.json")));
    assert_eq!(settings.event_name.as_deref(), Some("pull_request"));
    assert_eq!(settings.head, None);
    assert_eq!(
        settings.model.choice.to_string(),
        "anthropic/claude-example"
    );
    assert_eq!(settings.model.api_key.as_deref(), Some(KEY));
    assert_eq!(
        settings.model.base_url.as_deref(),
        Some("https://models.example.com/v1")
    );
    assert_eq!(
        settings.notice,
        Some(Notice::new(
            "Notice",
            "Prompts may train the provider's models."
        ))
    );
    assert_eq!(
        settings.limits,
        Limits {
            context_tokens: NonZeroU64::new(128_000).expect("a nonzero budget"),
            cost_micro_usd: 250_000,
            max_diff_bytes: 1_048_576,
            max_model_turns: NonZeroU32::new(24).expect("a nonzero limit"),
            wall_time: Duration::from_secs(540),
        }
    );
    assert!(settings.approve);
    assert!(!settings.dry_run);
    assert_eq!(settings.token, "example-token");
    assert_eq!(settings.reviewer, "github-actions[bot]");
}

#[test]
fn flags_name_the_pull_request_before_an_event() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let mut review = review(&tree);
    review.repository = Some("acme/app.web".to_owned());
    review.pull_request = NonZeroU64::new(12);

    // Act
    let settings = review.settings().expect("valid settings");

    // Assert
    assert_eq!(
        settings.source,
        Source::PullRequest(PullRequestRef {
            number: 12,
            owner: "acme".to_owned(),
            repository: "app.web".to_owned(),
        })
    );
}

#[test]
fn a_repository_that_is_not_owner_and_name_is_refused() {
    for repository in [
        "acme",
        "acme/",
        "/app",
        "acme/app/extra",
        "acme/..",
        "ac me/app",
    ] {
        // Arrange
        let tree = TempDir::new().expect("a temporary directory");
        let mut review = review(&tree);
        review.repository = Some(repository.to_owned());
        review.pull_request = NonZeroU64::new(1);

        // Act
        let error = refusal(review);

        // Assert
        assert_eq!(error, InvalidSettings::Repository, "{repository}");
    }
}

#[test]
fn no_event_and_no_flags_name_no_pull_request() {
    for event in [None, Some(PathBuf::new())] {
        // Arrange
        let tree = TempDir::new().expect("a temporary directory");
        let mut review = review(&tree);
        review.event = event;

        // Act
        let error = refusal(review);

        // Assert
        assert_eq!(error, InvalidSettings::MissingPullRequest);
        assert!(error.to_string().contains("GITHUB_EVENT_PATH"));
    }
}

#[test]
fn a_model_setting_set_only_in_part_names_what_to_set() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let cases: [RefusalCase; 4] = [
        (
            |review| review.model = None,
            InvalidSettings::MissingModel,
            "VISION_MODEL is not set",
        ),
        (
            |review| review.model = Some(String::new()),
            InvalidSettings::EmptyModel,
            "VISION_MODEL is empty",
        ),
        (
            |review| review.model = Some("anthropic".to_owned()),
            InvalidSettings::Model(InvalidModelChoice::Malformed),
            "VISION_MODEL is refused: expected provider/model",
        ),
        (
            |review| review.model = Some("qwen/qwen-plus".to_owned()),
            InvalidSettings::MissingBaseUrl,
            "set VISION_BASE_URL",
        ),
    ];
    for (change, expected, message) in cases {
        let mut review = review(&tree);
        change(&mut review);

        // Act
        let error = refusal(review);

        // Assert
        assert_eq!(error, expected);
        let text = error.to_string();
        assert!(text.contains(message), "{text}");
        assert!(!text.contains(KEY), "{text}");
    }
}

#[test]
fn a_missing_or_empty_key_is_refused_only_when_the_agent_is_built() {
    for key in [None, Some(String::new())] {
        // Arrange
        let tree = TempDir::new().expect("a temporary directory");
        let mut review = review(&tree);
        review.api_key = key;
        let settings = review.settings().expect("valid settings");

        // Act
        let refused = settings.model.agent();

        // Assert
        assert_eq!(settings.model.api_key, None);
        let error = refused.err().map(|error| error.to_string());
        assert_eq!(
            error.as_deref(),
            Some(
                "VISION_MODEL needs VISION_API_KEY unless it is an openai-compatible model: set \
                 the key"
            )
        );
    }
}

#[test]
fn a_model_with_its_key_builds_an_agent() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let settings = review(&tree).settings().expect("valid settings");

    // Act
    let agent = settings.model.agent();

    // Assert
    assert!(agent.is_ok());
}

#[test]
fn an_openai_compatible_model_needs_no_key_and_an_empty_base_url_is_unset() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let mut review = review(&tree);
    review.model = Some("openai-compatible/example-model".to_owned());
    review.api_key = None;
    review.base_url = Some(String::new());
    review.notice = Some("  ".to_owned());

    // Act
    let settings = review.settings().expect("valid settings");

    // Assert
    assert_eq!(settings.model.api_key, None);
    assert_eq!(settings.model.base_url, None);
    assert_eq!(settings.notice, None);
}

#[test]
fn a_base_url_that_is_refused_is_never_quoted() {
    for (url, expected) in [
        ("not a url", InvalidSettings::BaseUrl),
        ("ftp://models.example.com", InvalidSettings::BaseUrl),
        (
            "https://user:secret@models.example.com",
            InvalidSettings::BaseUrl,
        ),
        (
            "https://models.example.com/v1?key=secret",
            InvalidSettings::BaseUrl,
        ),
        (
            "https://models.example.com/v1#secret",
            InvalidSettings::BaseUrl,
        ),
        ("unix:/run/secret", InvalidSettings::BaseUrl),
        (
            " https://models.example.com/secret",
            InvalidSettings::BaseUrl,
        ),
        (
            "https://models.example.com/secret\n",
            InvalidSettings::BaseUrl,
        ),
        ("https:models.example.com/secret", InvalidSettings::BaseUrl),
        (
            "http://models.example.com/secret",
            InvalidSettings::CleartextKey,
        ),
    ] {
        // Arrange
        let tree = TempDir::new().expect("a temporary directory");
        let mut review = review(&tree);
        review.base_url = Some(url.to_owned());

        // Act
        let error = refusal(review);

        // Assert
        assert_eq!(error, expected, "{url}");
        assert!(!error.to_string().contains("secret"), "{error}");
    }
}

#[test]
fn plain_http_is_allowed_to_a_loopback_address_or_without_a_key() {
    for (url, key) in [
        ("http://127.0.0.1:11434/v1", Some(KEY)),
        ("http://localhost:8080/v1", Some(KEY)),
        ("http://[::1]:8080/v1", Some(KEY)),
        ("http://models.example.com/v1", None),
    ] {
        // Arrange
        let tree = TempDir::new().expect("a temporary directory");
        let mut review = review(&tree);
        review.model = Some("openai-compatible/example-model".to_owned());
        review.api_key = key.map(str::to_owned);
        review.base_url = Some(url.to_owned());

        // Act
        let settings = review.settings();

        // Assert
        assert!(settings.is_ok(), "{url}");
    }
}

#[test]
fn the_head_commit_is_a_commit_hash_and_no_action_means_opened() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let mut named = review(&tree);
    named.head_sha = Some("0123456789ABCDEF0123456789ABCDEF01234567".to_owned());
    named.actions = vec![String::new()];
    named.event_name = Some(String::new());
    let mut empty = review(&tree);
    empty.head_sha = Some(String::new());
    let mut invalid = review(&tree);
    invalid.head_sha = Some("main".to_owned());

    // Act
    let named = named.settings().expect("valid settings");
    let empty = empty.settings().expect("valid settings");
    let invalid = refusal(invalid);

    // Assert
    assert_eq!(
        named.head.as_ref().map(HeadSha::as_str),
        Some("0123456789abcdef0123456789abcdef01234567")
    );
    assert_eq!(named.actions, ["opened"]);
    assert_eq!(named.event_name, None);
    assert_eq!(empty.head, None);
    assert_eq!(invalid, InvalidSettings::HeadSha);
    assert!(invalid.to_string().contains("VISION_HEAD_SHA"), "{invalid}");
}

#[test]
fn the_tree_and_token_must_be_set() {
    // Arrange
    let tree = TempDir::new().expect("a temporary directory");
    let cases: [RefusalCase; 4] = [
        (
            |review| review.tree = None,
            InvalidSettings::MissingTree,
            "VISION_TREE is not set",
        ),
        (
            |review| review.tree = Some(PathBuf::from("/nonexistent/checkout")),
            InvalidSettings::Tree,
            "VISION_TREE is not a directory",
        ),
        (
            |review| review.github_token = None,
            InvalidSettings::MissingToken,
            "GITHUB_TOKEN is not set",
        ),
        (
            |review| review.github_token = Some(String::new()),
            InvalidSettings::MissingToken,
            "GITHUB_TOKEN is not set",
        ),
    ];
    for (change, expected, message) in cases {
        let mut review = review(&tree);
        change(&mut review);

        // Act
        let error = refusal(review);

        // Assert
        assert_eq!(error, expected);
        assert!(error.to_string().contains(message), "{error}");
    }
}

#[test]
fn each_action_input_names_a_flag_and_keeps_its_default() {
    // Arrange
    let flags = review_flags();
    let (inputs, _, _) = action();

    // Act
    // Each input's name and default, and the default of the flag it names,
    // its values joined by commas.
    let defaults: Vec<_> = inputs
        .iter()
        .map(|(name, input)| {
            let name = name.as_str().expect("an input name");
            let flag_default = flag(&flags, name).map(|flag| {
                flag.get_default_values()
                    .iter()
                    .map(|value| value.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(",")
            });

            (name, input["default"].as_str(), flag_default)
        })
        .collect();

    // Assert
    assert_eq!(inputs["approve"]["default"].as_str(), Some("false"));
    for (name, input_default, flag_default) in defaults {
        assert!(flag_default.is_some(), "the input `{name}` names no flag");
        let flag_default = flag_default.unwrap_or_default();
        match input_default {
            // The job's own value, such as its token.
            Some(expression) if expression.starts_with("${{") => {}
            Some(value) if !flag_default.is_empty() => assert_eq!(value, flag_default, "{name}"),
            other => assert!(matches!(other, None | Some("")), "{name}: {other:?}"),
        }
    }
}

#[test]
fn the_action_passes_each_input_to_its_flag() {
    // Arrange
    let flags = review_flags();
    let (inputs, environment, script) = action();

    // Act
    let passed: Vec<(&str, &str)> = environment
        .iter()
        .filter_map(|(variable, value)| Some((input_name(value.as_str()?)?, variable.as_str()?)))
        .collect();

    // Assert
    let mut read: Vec<&str> = passed.iter().map(|(input, _)| *input).collect();
    read.sort_unstable();
    let mut declared: Vec<&str> = inputs.keys().filter_map(Value::as_str).collect();
    declared.sort_unstable();
    assert_eq!(read, declared);
    for (input, variable) in passed {
        let by_variable = flag(&flags, input)
            .and_then(Arg::get_env)
            .is_some_and(|name| name.to_str() == Some(variable));
        let by_flag =
            script.contains(&format!("--{input}")) && script.contains(&format!("\"${variable}\""));
        assert!(
            by_variable || by_flag,
            "the input `{input}` reaches no flag through `{variable}`"
        );
    }
    for variable in environment
        .keys()
        .filter_map(Value::as_str)
        .filter(|variable| variable.starts_with("VISION_") || variable.starts_with("GITHUB_"))
    {
        assert!(
            flags
                .iter()
                .any(|flag| flag.get_env().and_then(OsStr::to_str) == Some(variable)),
            "no flag reads `{variable}`"
        );
    }
}
