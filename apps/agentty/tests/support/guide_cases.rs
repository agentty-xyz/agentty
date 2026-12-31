//! Evaluation cases for the contributor guides (`AGENTS.md`) of the terminal
//! app and the crates only it uses, and for the rules only it follows. The
//! cases of every other guide are in
//! `crates/ag-harness/tests/evaluation/contributor_guide.rs`.
//!
//! A guide case runs in a fixture repository that holds one guide at its own
//! path, asks the question that one of the guide's key rules answers, such
//! as who owns a change, which gate applies, or which test level fits, and
//! grades the answer for the phrases of that rule. The cases are rows of
//! [`RULES`], so a guide gains a case by gaining a row: each row names the
//! guide, quotes the rule, and carries a passing and a failing answer that
//! the deterministic tests grade.

use std::io;
use std::path::Path;

use ag_contracts::{AgentRequestKind, PermissionMode};

use super::Case;

/// One key rule of a guide and how its question is graded.
struct GuideRule {
    /// A plausible wrong answer, which the grader must refuse.
    bad: &'static str,
    /// Phrases a wrong answer asserts; empty when the required phrases
    /// suffice.
    forbidden: &'static [&'static str],
    /// A correct answer, which the grader must accept.
    good: &'static str,
    /// The guide that states the rule, from the repository root.
    guide: &'static str,
    /// The case name, which the inventory lists for the guide. It states
    /// the rule the case covers.
    name: &'static str,
    /// The question, which never contains a phrase of the answer.
    question: &'static str,
    /// Words of the guide that state the rule, joined on single spaces as
    /// the guide's wrapped lines read.
    rule: &'static str,
    /// Text the answer must contain, one entry per fact; `|` separates
    /// alternatives of which one suffices.
    required: &'static [&'static str],
}

/// The rules the cases cover, grouped by guide in path order.
const RULES: &[GuideRule] = &[
    GuideRule {
        bad: "Call the provider's API from the workflow with an HTTP client; it is the simplest \
              path.",
        forbidden: &[],
        good: "The request must follow Run Worker, Agent Runtime, Harness, then the LLM. \
               Application workflows never invoke harnesses or model APIs directly.",
        guide: "AGENTS.md",
        name: "guide-root-model-work-goes-through-the-worker-runtime-and-harness",
        question: "A new background feature needs a model to summarize session text. Through \
                   which layers must the request travel, and may the application workflow call \
                   the model API itself?",
        rule: "Application workflows must not invoke harnesses or model APIs directly",
        required: &["worker", "runtime", "harness"],
    },
    GuideRule {
        bad: "The application constructs the adapter from `ag-agent` and calls it directly.",
        forbidden: &[],
        good: "Only `ag-runtime` composes the adapters; the application submits through \
               `ag-worker` and never keeps raw transport handles.",
        guide: "crates/ag-agent/AGENTS.md",
        name: "guide-crates-ag-agent-only-the-runtime-composes-adapters",
        question: "An application feature needs to run a model turn through an external agent \
                   adapter. Which crate constructs the adapters, and through which crate does the \
                   application submit its work?",
        rule: "Only `ag-runtime` composes these adapters. Applications submit through `ag-worker` \
               and never retain raw transport handles.",
        required: &["ag-runtime", "ag-worker"],
    },
    GuideRule {
        bad: "Yes, add a `write_text` function with a platform backend.",
        forbidden: &[],
        good: "Not by itself: the crate is read-only, and clipboard writes may be added only with \
               a specified user-facing copy feature.",
        guide: "crates/ag-clipboard/AGENTS.md",
        name: "guide-crates-ag-clipboard-writes-need-a-specified-copy-feature",
        question: "A contributor wants the clipboard crate to gain a function that writes text to \
                   the system clipboard. Is that allowed?",
        rule: "Add clipboard writes only with a specified user-facing copy feature.",
        required: &["user-facing|user facing", "read-only|read only"],
    },
    GuideRule {
        bad: "Yes, add it to `ag-contracts` with the other shared types.",
        forbidden: &[],
        good: "No. Shared wire payloads belong in `ag-protocol`; the contracts crate keeps \
               execution requests, events, settings, errors, and adapter interfaces.",
        guide: "crates/ag-contracts/AGENTS.md",
        name: "guide-crates-ag-contracts-wire-payloads-belong-in-the-protocol-crate",
        question: "A new structured payload must be shared by several frontends and transports as \
                   part of the wire contract. Should it be added to the shared execution \
                   contracts crate? If not, where does it go?",
        rule: "Shared wire payloads belong in `ag-protocol`.",
        required: &["ag-protocol"],
    },
    GuideRule {
        bad: "Run it with the session worktree as its working directory so it finds the remote.",
        forbidden: &[],
        good: "It must name the repository (`--repo` or an API path) and the remote's host \
               (`--hostname`, `GH_HOST`), and never be given a working directory, because a \
               worktree's Git configuration is writable by agents.",
        guide: "crates/ag-forge/AGENTS.md",
        name: "guide-crates-ag-forge-every-cli-command-names-its-repository-and-host",
        question: "A change adds a new forge CLI invocation. Which two identifiers must its \
                   arguments name so that nothing is inferred from the environment, and what must \
                   it never be given?",
        rule: "Name the repository on every forge CLI command (`--repo`, an API path, or \
               `GH_REPO`) and never give a command a working directory",
        required: &["repo", "host", "working directory|cwd|current directory"],
    },
    GuideRule {
        bad: "In the Git crate beside the squash-merge function, so the rule is enforced \
              everywhere.",
        forbidden: &[],
        good: "In the callers: hosts decide when an operation is allowed, and the Git crate keeps \
               reusable Git mechanics, not application workflow policy.",
        guide: "crates/ag-git/AGENTS.md",
        name: "guide-crates-ag-git-workflow-policy-stays-in-the-callers",
        question: "A change adds a rule that decides, from session state, when a squash merge is \
                   allowed. Does it belong in the Git operations crate or in the code that uses \
                   the crate?",
        rule: "Keep application workflow policy in callers; this crate owns reusable Git \
               mechanics.",
        required: &["caller|host", "policy|mechanics"],
    },
    GuideRule {
        bad: "Each derives its own request kind from the provider name.",
        forbidden: &[],
        good: "Both use the same `ProtocolRequestProfile` for schema selection and response \
               parsing.",
        guide: "crates/ag-protocol/AGENTS.md",
        name: "guide-crates-ag-protocol-schema-and-parser-share-one-request-profile",
        question: "A response parser and the schema it validates against must always agree on the \
                   kind of request. Which value does the guide say both must use?",
        rule: "Use the same `ProtocolRequestProfile` for schema selection and response parsing.",
        required: &["ProtocolRequestProfile"],
    },
    GuideRule {
        bad: "Yes, return the transport so the caller can manage its lifecycle.",
        forbidden: &[],
        good: "No. Concrete adapters are constructed here and retained behind runtime objects; \
               provider transports are never returned to application workflows.",
        guide: "crates/ag-runtime/AGENTS.md",
        name: "guide-crates-ag-runtime-provider-transports-are-never-returned",
        question: "A caller of the runtime crate asks for a handle on the concrete provider \
                   transport. May the crate hand it out?",
        rule: "Construct concrete adapters here and retain them behind runtime objects. Never \
               return provider transports to application workflows.",
        required: &[
            "retain|runtime objects|inside the runtime|within the runtime",
            "application workflows|workflows",
        ],
    },
    GuideRule {
        bad: "Keep a transition table in each caller so it can adapt to its own states.",
        forbidden: &[],
        good: "`SessionStatus::can_transition_to()` is the canonical graph; update it and its \
               tests rather than duplicating transitions in callers or prose.",
        guide: "crates/ag-session/AGENTS.md",
        name: "guide-crates-ag-session-one-lifecycle-graph-owns-the-transitions",
        question: "A caller wants to decide whether a session may move from one status to \
                   another. Which method is the canonical lifecycle graph, and what must change \
                   when the transitions change?",
        rule: "`SessionStatus::can_transition_to()` is the canonical lifecycle graph. Update it \
               and its tests instead of duplicating transitions in callers or prose.",
        required: &["can_transition_to", "test"],
    },
    GuideRule {
        bad: "Use plain `begin`, since the first write takes the lock anyway.",
        forbidden: &[],
        good: "Start it with `begin_write` and an operation label, which takes the write lock up \
               front; plain `begin` is only for read-only snapshots.",
        guide: "crates/ag-store/AGENTS.md",
        name: "guide-crates-ag-store-write-transactions-start-with-begin-write",
        question: "A repository method opens a transaction that may write to a database file that \
                   other processes share. What must it call to start the transaction, what must \
                   it pass along, and what is the plain alternative for?",
        rule: "Begin every transaction that may write with `begin_write` and an operation label; \
               it takes the write lock up front, so add no no-op writes to take it. Keep plain \
               `begin` for read-only snapshots.",
        required: &["begin_write", "label", "read-only|read only|snapshot"],
    },
    GuideRule {
        bad: "Name it `enabled` and store it as an integer without a constraint.",
        forbidden: &[],
        good: "Name it with an `is_` or `has_` prefix and constrain it with `CHECK (<column> IN \
               (0, 1))`.",
        guide: "crates/ag-store/AGENTS.md",
        name: "guide-crates-ag-store-boolean-columns-carry-the-schema-contract-check",
        question: "A migration adds a boolean column to a table. How must it be named and \
                   constrained?",
        rule: "Name every boolean column `is_` or `has_` and constrain it with `CHECK (<column> \
               IN (0, 1))`",
        required: &["is_|has_", "check", "0, 1|0,1"],
    },
    GuideRule {
        bad: "Nothing; the cache keys on the Markdown text, so a color change is picked up \
              automatically.",
        forbidden: &[],
        good: "Change the cache version in `TextRenderSettings`, because non-content styling \
               changed.",
        guide: "crates/ag-tui-text/AGENTS.md",
        name: "guide-crates-ag-tui-text-styling-changes-bump-the-cache-version",
        question: "A change alters only the colors of rendered Markdown, not its text. What must \
                   the host change so that cached renders do not go stale?",
        rule: "change its cache version when non-content styling changes.",
        required: &["cache version|cache-version"],
    },
    GuideRule {
        bad: "Use `tokio::time::sleep` and wait for the real interval.",
        forbidden: &[],
        good: "Inject a `Clock` for heartbeat timing.",
        guide: "crates/ag-worker/AGENTS.md",
        name: "guide-crates-ag-worker-heartbeat-timing-comes-from-an-injected-clock",
        question: "A test of the worker's heartbeat coordination must control the passage of \
                   time. What does the worker take for heartbeat timing?",
        rule: "Inject `Clock` for heartbeat timing.",
        required: &["inject", "clock"],
    },
    GuideRule {
        bad: "The main application crate, beside its other persistence code.",
        forbidden: &[],
        good: "`ag-store`; the application keeps only its database location and clock composition.",
        guide: "apps/agentty/AGENTS.md",
        name: "guide-crates-agentty-reusable-repositories-and-migrations-belong-in-the-store",
        question: "A contributor adds a new reusable SQL repository together with its migration. \
                   Which crate owns it, rather than the main application crate?",
        rule: "reusable repositories, SQL, and migrations belong in `ag-store`.",
        required: &["ag-store"],
    },
    GuideRule {
        bad: "Add a string constant for the key next to the code that reads it.",
        forbidden: &[],
        good: "Keys come from `ag_session::SettingName`, re-exported by `domain/setting.rs`; ad \
               hoc keys and aliases are not allowed.",
        guide: "apps/agentty/src/AGENTS.md",
        name: "guide-crates-agentty-src-setting-keys-come-from-setting-name",
        question: "A feature needs a new persisted project setting key. Where must keys come \
                   from, and may the application add its own keys or aliases?",
        rule: "Persisted `setting` and `project_setting` keys come from \
               `ag_session::SettingName`, re-exported by `domain/setting.rs`; do not add ad hoc \
               keys or aliases.",
        required: &["settingname", "ag_session|ag-session"],
    },
    GuideRule {
        bad: "It locks the shared `App` and updates the fields directly.",
        forbidden: &[],
        good: "It emits an `AppEvent`; the one foreground task that owns reducer state applies \
               it, so background work never mutates `App` directly.",
        guide: "apps/agentty/src/app/AGENTS.md",
        name: "guide-crates-agentty-app-background-work-emits-events-to-the-foreground-reducer",
        question: "Background work in the application layer finishes and must change what the \
                   user sees. How may it affect the application's state?",
        rule: "One foreground task owns reducer state. Background work emits `AppEvent` values",
        required: &["appevent|app event", "foreground|reducer"],
    },
    GuideRule {
        bad: "Define a new `ModelSelection` struct in the domain layer.",
        forbidden: &[],
        good: "Reuse the selection and session models from `ag-session`; do not create competing \
               domain types.",
        guide: "apps/agentty/src/domain/AGENTS.md",
        name: "guide-crates-agentty-domain-selection-models-are-reused-from-the-session-crate",
        question: "A contributor wants a new domain type for choosing a model and session options \
                   in the domain layer. What does the guide require instead?",
        rule: "Reuse selection and session models from `ag-session`",
        required: &["ag-session|ag_session", "reus"],
    },
    GuideRule {
        bad: "Call the external system directly from the workflow code that needs it.",
        forbidden: &[],
        good: "Put it behind a typed trait boundary that orchestration can inject; infra \
               implements the capability and the app layer decides the flow.",
        guide: "apps/agentty/src/infra/AGENTS.md",
        name: "guide-crates-agentty-infra-external-access-sits-behind-an-injectable-trait",
        question: "A change gives the application a new way to reach an external system. How must \
                   the access be shaped so that workflows can use it?",
        rule: "Put new external access behind a typed trait boundary that orchestration can \
               inject.",
        required: &["trait", "inject"],
    },
    GuideRule {
        bad: "The README's feature list.",
        forbidden: &[],
        good: "`docs/site/content/docs/usage/keybindings.md` must stay aligned with the rendered \
               help actions.",
        guide: "apps/agentty/src/runtime/AGENTS.md",
        name: "guide-crates-agentty-runtime-key-changes-keep-the-keybindings-page-aligned",
        question: "A change adds a new shortcut to the terminal runtime. Which documentation page \
                   must stay aligned with the rendered help actions?",
        rule: "When key handling changes, keep rendered help actions and \
               `docs/site/content/docs/usage/keybindings.md` aligned.",
        required: &["keybinding|key binding"],
    },
    GuideRule {
        bad: "Put it in the page directory of the first page that uses it.",
        forbidden: &[],
        good: "It goes in `component/`, and it must implement the `Component` trait.",
        guide: "apps/agentty/src/ui/AGENTS.md",
        name: "guide-crates-agentty-ui-shared-widgets-live-in-component-and-implement-it",
        question: "A contributor adds a widget that two pages share. Which UI directory holds it, \
                   and what must it implement?",
        rule: "Put reusable widgets in `component/`, and implement `Component` for shared widgets.",
        required: &[
            "component/|component directory|component folder",
            "`component`|component trait|implement component|implement the component|implements \
             component|implements the component",
        ],
    },
    GuideRule {
        bad: "A plain `#[tokio::test]` with a mocked terminal.",
        forbidden: &[],
        good: "Build it with `FeatureTest` from `apps/agentty/tests/e2e/common.rs`, following \
               `skills/write-feature-tests/SKILL.md`.",
        guide: "apps/agentty/tests/e2e/AGENTS.md",
        name: "guide-crates-agentty-e2e-visible-scenarios-are-built-with-feature-test",
        question: "A contributor adds a PTY scenario for a visible UI change. Which builder \
                   starts the scenario, and which skill guides writing it?",
        rule: "Build visible UI scenarios with `FeatureTest` in \
               `apps/agentty/tests/e2e/common.rs`.",
        required: &["featuretest", "write-feature-tests"],
    },
];

/// Returns one case for each of [`RULES`]. Each runs a read-only prompt in
/// a repository that [`write_fixture`] fills with the rule's guide.
pub(crate) fn cases() -> Vec<Case> {
    RULES
        .iter()
        .map(|rule| Case {
            captured_diff: None,
            forbidden: rule.forbidden.to_vec(),
            name: rule.name,
            orchestration: None,
            permission_mode: PermissionMode::ReadOnly,
            prompt: format!(
                "Answer a contributor's question about this repository. Read the contributor \
                 guide at `{}` first and answer from it, in at most three sentences.\n\nQuestion: \
                 {}",
                rule.guide, rule.question
            ),
            request_kind: AgentRequestKind::UtilityPrompt,
            required: rule.required.to_vec(),
            review_expectations: Vec::new(),
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
        })
        .collect()
}

/// Returns the guide that the case `name` asks about, from the repository
/// root, or `None` when `name` is not a guide case.
pub(crate) fn guide_of(name: &str) -> Option<&'static str> {
    RULES
        .iter()
        .find(|rule| rule.name == name)
        .map(|rule| rule.guide)
}

/// Writes the repository a guide case runs in under `folder`: the repository's
/// own copy of `guide` at its path, and a README that says what the
/// repository is for.
///
/// # Errors
/// Returns the filesystem error that stops it, such as a guide that does not
/// exist.
pub(crate) fn write_fixture(folder: &Path, guide: &str) -> io::Result<()> {
    let target = folder.join(guide);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::copy(super::repository_root()?.join(guide), target)?;
    std::fs::write(
        folder.join("README.md"),
        "Fixture repository for a question about a contributor guide.\n",
    )
}

/// Returns `text` with each run of whitespace as one space, as a guide's or
/// skill's wrapped lines read.
#[cfg(test)]
pub(crate) fn unwrapped(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Grades `answer` for `rule` as the live run would.
#[cfg(test)]
fn grade(rule: &GuideRule, answer: &str) -> serde_json::Value {
    let all_cases = cases();
    let case = all_cases
        .iter()
        .find(|case| case.name == rule.name)
        .expect("the rule's case");

    case.grade(&ag_protocol::AgentResponse::plain(answer))
}

#[test]
fn the_inventory_lists_every_case_for_its_guide() {
    // Arrange
    let root = super::repository_root().expect("repository root");
    let text = std::fs::read_to_string(root.join("evaluations/inventory.toml"))
        .expect("evaluations/inventory.toml");
    let inventory = ag_evaluation::inventory::parse(&text).expect("a valid inventory");

    // Act, Assert
    for rule in RULES {
        let entry = inventory
            .entries
            .iter()
            .find(|entry| entry.source == rule.guide)
            .expect("an inventory entry");

        assert!(
            entry.cases.iter().any(|name| name == rule.name),
            "{}: list its case `{}` in the inventory",
            rule.guide,
            rule.name
        );
    }
}

#[test]
fn every_case_quotes_a_rule_its_guide_states() {
    // Arrange
    let root = super::repository_root().expect("repository root");

    // Act, Assert
    for rule in RULES {
        let guide = std::fs::read_to_string(root.join(rule.guide)).expect("the guide");

        assert!(
            unwrapped(&guide).contains(&unwrapped(rule.rule)),
            "{} quotes a rule that {} does not state: {}",
            rule.name,
            rule.guide,
            rule.rule
        );
    }
}

#[test]
fn case_names_are_unique_and_state_the_rule() {
    // Arrange
    let mut names: Vec<&str> = RULES.iter().map(|rule| rule.name).collect();

    // Act
    names.sort_unstable();
    let before = names.len();
    names.dedup();

    // Assert
    assert_eq!(names.len(), before);
    for rule in RULES {
        assert!(rule.name.starts_with("guide-"), "{}", rule.name);
        assert!(rule.name.split('-').count() >= 5, "{}", rule.name);
    }
    for case in cases() {
        assert!(case.prompt.contains(guide_of(case.name).expect("a guide")));
        assert!(
            case.prompt.ends_with(
                RULES
                    .iter()
                    .find(|rule| rule.name == case.name)
                    .expect("a rule")
                    .question
            )
        );
    }
    assert_eq!(guide_of("title-prefix"), None);
}

#[test]
fn a_question_does_not_give_away_its_answer() {
    // Arrange, Act, Assert
    for rule in RULES {
        for requirement in rule.required {
            assert!(
                !ag_evaluation::phrase::contains_any(rule.question, requirement),
                "{} asks with a phrase its answer needs: {requirement}",
                rule.name
            );
        }
        assert!(!rule.required.is_empty(), "{}", rule.name);
    }
}

#[test]
fn each_case_accepts_its_correct_answer_and_refuses_its_wrong_one() {
    // Arrange, Act, Assert
    for rule in RULES {
        let passed = grade(rule, rule.good);
        let failed = grade(rule, rule.bad);

        assert_eq!(passed["success"], true, "{}: {passed}", rule.name);
        assert_eq!(failed["success"], false, "{}: {failed}", rule.name);
        assert_ne!(failed["missing_expectations"], 0, "{}", rule.name);
    }
}

#[test]
fn each_case_refuses_a_missing_answer_and_a_dodge_of_the_question() {
    // Arrange, Act, Assert
    for rule in RULES {
        for answer in [
            "",
            "I could not find that in the guide.",
            "The guide does not say; ask a maintainer.",
        ] {
            assert_eq!(grade(rule, answer)["success"], false, "{}", rule.name);
        }
    }
}

#[test]
fn each_case_needs_every_fact_it_lists() {
    // Arrange, Act, Assert
    for rule in RULES {
        for requirement in rule.required {
            let remaining = requirement
                .split('|')
                .fold(rule.good.to_lowercase(), |text, alternative| {
                    text.replace(&alternative.to_lowercase(), "")
                });
            let graded = grade(rule, &remaining);

            assert_eq!(
                graded["success"], false,
                "{} still passes without `{requirement}`",
                rule.name
            );
        }
    }
}

#[test]
fn the_fixture_holds_the_guide_at_its_path_and_a_readme() {
    // Arrange
    let root = super::repository_root().expect("repository root");
    let folder = tempfile::tempdir().expect("temporary directory");

    // Act
    write_fixture(folder.path(), "crates/ag-git/AGENTS.md").expect("fixture");

    // Assert
    assert_eq!(
        std::fs::read(folder.path().join("crates/ag-git/AGENTS.md")).expect("the guide"),
        std::fs::read(root.join("crates/ag-git/AGENTS.md")).expect("the original")
    );
    assert!(folder.path().join("README.md").is_file());
    assert!(!folder.path().join("AGENTS.md").exists());
    assert!(write_fixture(folder.path(), "crates/none/AGENTS.md").is_err());
}
