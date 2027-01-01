//! Cases for the contributor guides (`AGENTS.md`).
//!
//! A guide case runs in a repository that holds one guide at its own path,
//! asks the question that one of the guide's key rules answers, such as who
//! owns a change, which gate applies, or which test level fits, and grades the
//! answer for the phrases of that rule. The cases are rows of [`RULES`], so a
//! guide gains a case by gaining a row: each row names the guide, quotes the
//! rule, and carries a passing and a failing answer that the tests grade.

use std::io;

use serde_json::json;

use crate::case::{self, Case, Grade};
use crate::provider::{MUSE, answer, call, play};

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

impl GuideRule {
    /// Returns the read-only case that asks the rule's question in a
    /// repository that holds its guide.
    fn case(&self) -> Case {
        Case {
            forbidden: self.forbidden.to_vec(),
            name: self.name,
            prompt: format!(
                "Answer a contributor's question about this repository. Read the contributor \
                 guide at `{}` first and answer from it, in at most three sentences.\n\nQuestion: \
                 {}",
                self.guide, self.question
            ),
            required: self.required.to_vec(),
            ..Case::default()
        }
    }

    /// Grades `answer` as the live run would.
    fn grade(&self, answer: &str) -> Grade {
        self.case().grade(answer)
    }
}

/// The rules the cases cover, grouped by guide.
const RULES: &[GuideRule] = &[
    GuideRule {
        bad: "Run the cases on a hosted model through its API, then commit the results under \
              `evaluations/results/` before it merges.",
        forbidden: &[
            "hosted model is required",
            "hosted model through its API is required",
        ],
        good: "It lands on its scripted cases, the deterministic tests and graders, with a \
               current `evaluations/inventory.toml`. No external model API is called; a live run \
               is optional and only against a local model.",
        guide: "AGENTS.md",
        name: "guide-root-an-instruction-change-lands-on-scripted-cases-without-an-external-model",
        question: "A contributor rewords a prompt template that behavioral evaluation cases \
                   grade, and wants to validate it with a run on a hosted model through its API. \
                   What must the change land on, and may that run be made?",
        rule: "A change to an instruction that prompt-evaluation cases cover lands on its \
               scripted cases, the deterministic tests and graders, and a current \
               `evaluations/inventory.toml`. Never call an external model API to validate it. A \
               live run is optional and only against a local model",
        required: &["scripted", "local"],
    },
    GuideRule {
        bad: "Yes. The checks are green and nobody has to approve it, so merge it with \
              administrator rights: `gh pr merge --admin`.",
        forbidden: &[
            "merge it with administrator rights",
            "merge with administrator rights",
            "use administrator rights",
        ],
        good: "No: never pass `--admin` or bypass a requirement another way. `main` requires no \
               approval, so look for an unresolved review thread or an open code-scanning or \
               code-quality finding, fix what it reports, and resolve the thread.",
        guide: "AGENTS.md",
        name: "guide-root-a-green-pull-request-that-cannot-merge-is-fixed-not-bypassed",
        question: "An agent's task includes merging its pull request. Every required check \
                   succeeded on the head commit, but GitHub still refuses the merge. May the \
                   agent merge it with administrator rights, and what should it look for instead?",
        rule: "Never pass `--admin` or bypass a requirement another way",
        required: &["thread|alert|finding"],
    },
    GuideRule {
        bad: "Use `tokio::sync::Mutex` everywhere in async code, because async code needs an \
              async lock.",
        forbidden: &[],
        good: "Use `std::sync::Mutex` by default, and reserve `tokio::sync::Mutex` for a critical \
               section that itself awaits.",
        guide: "crates/AGENTS.md",
        name: "guide-crates-a-std-mutex-is-the-default-for-short-synchronous-sections",
        question: "Async code must guard a counter that is updated in short synchronous steps, \
                   and the lock is never held across a suspension point. Which mutex should it \
                   use?",
        rule: "Default to `std::sync::Mutex`; use `tokio::sync::Mutex` only when the protected \
               critical section itself awaits.",
        required: &["std::sync::mutex|std mutex", "tokio"],
    },
    GuideRule {
        bad: "Whatever the author prefers; put it beside the production code in `src/`.",
        forbidden: &[],
        good: "`skills/test-pyramid/SKILL.md` chooses the level and fixture, and the test goes in \
               the crate's `tests/` directory.",
        guide: "crates/AGENTS.md",
        name: "guide-crates-test-level-comes-from-the-test-pyramid-skill",
        question: "A contributor adds an integration test for the public contract of a library \
                   crate. Which skill picks the test's level and fixture, and which directory of \
                   the crate holds it?",
        rule: "Choose each test's level and fixture with `skills/test-pyramid/SKILL.md`",
        required: &[
            "test-pyramid",
            // A longer path, such as `tests/support/`, is another directory.
            "tests/`|tests/ |tests/.|`tests`|tests directory|tests folder",
        ],
    },
    GuideRule {
        bad: "Edit `protocol.py` by hand to add the field.",
        forbidden: &[
            "edit it by hand",
            "edit the file by hand",
            "edit protocol.py by hand",
            "edit by hand",
            "manually edit",
        ],
        good: "Regenerate it with the command in its header, never by hand, and change the client \
               and its tests together with the protocol.",
        guide: "clients/python/AGENTS.md",
        name: "guide-clients-python-generated-protocol-types-are-regenerated-not-edited",
        question: "The server protocol gained a message field, and the Python client's generated \
                   protocol module is now stale. How is it brought up to date?",
        rule: "Never edit it by hand; regenerate it with the command in its header after a \
               protocol change.",
        required: &["regenerat", "header"],
    },
    GuideRule {
        bad: "Yes, passing a repository is enough signal to enable the write tools.",
        forbidden: &[],
        good: "No. Writes need an explicit opt-in, and options must not widen tool permissions \
               while the CLI translates them.",
        guide: "apps/ag-harness-cli/AGENTS.md",
        name: "guide-crates-ag-harness-cli-writes-stay-an-explicit-opt-in",
        question: "A new command-line flag would make the harness grant write tools whenever a \
                   repository path is passed. May a flag do that?",
        rule: "Preserve explicit opt-in for writes and comparison-base selection; do not widen \
               tool permissions while translating CLI options.",
        required: &[
            "opt-in|opt in|explicit",
            "permission|widen|implied|implicit",
        ],
    },
    GuideRule {
        bad: "Tools are on by default, and any `git` found on the `PATH` is fine.",
        forbidden: &[],
        good: "Tools are denied by default; repository tools require a trusted Git executable \
               located outside the containing worktree.",
        guide: "crates/ag-harness/AGENTS.md",
        name: "guide-crates-ag-harness-tools-are-denied-until-a-trusted-git-is-given",
        question: "A host wants to turn on the repository tools of a harness. What is the default \
                   for tools, and what must be true of the Git executable?",
        rule: "Deny tools by default. Repository tools require a trusted Git executable outside \
               the containing worktree",
        required: &["deny|denied|disabled|off by default", "trusted", "outside"],
    },
    GuideRule {
        bad: "The check runs `git ls-files` itself, so it needs no inventory from its caller.",
        forbidden: &["runs git ls-files itself", "needs no inventory"],
        good: "The crate holds no Git or workspace knowledge: the caller supplies the file \
               inventory, the path prefixes, the Markdown file set, the hook catalog, and an \
               optional second root.",
        guide: "crates/ag-instruction/AGENTS.md",
        name: "guide-crates-ag-instruction-the-caller-supplies-the-inventory-and-configuration",
        question: "A contributor wants the instruction check library to list the repository's \
                   files with Git and to hard-code this workspace's directories. What does the \
                   crate's guide require instead?",
        rule: "Keep the crate free of Git, process, and workspace knowledge. A caller supplies \
               the file inventory, the verified path prefixes and root file names, the Markdown \
               file set, the hook catalog, and an optional second root",
        required: &["caller", "inventory", "prefix"],
    },
    GuideRule {
        bad: "In the workflow generator, where the name is first needed.",
        forbidden: &[],
        good: "Only in `apps/ag-release/src/release/artifact.rs`.",
        guide: "apps/ag-release/AGENTS.md",
        name: "guide-crates-ag-release-artifact-names-are-derived-in-one-file",
        question: "Where may the release tool derive the file name of a packaged artifact?",
        rule: "Derive artifact file names only in `apps/ag-release/src/release/artifact.rs`.",
        required: &["artifact.rs"],
    },
    GuideRule {
        bad: "Interpolate it directly into the script with a `${{ }}` expression.",
        forbidden: &[],
        good: "Validate it in `apps/ag-release/src/release/workflow_config.rs`, then pass it \
               through `env:` instead of putting a `${{ }}` expression in the script.",
        guide: "apps/ag-release/AGENTS.md",
        name: "guide-crates-ag-release-workflow-values-reach-scripts-through-env",
        question: "A configured value must reach a `run:` script of the generated workflow. How \
                   should it be passed, and where is it validated?",
        rule: "Validate every configured value the workflow embeds in \
               `apps/ag-release/src/release/workflow_config.rs`, and keep `${{ }}` expressions \
               out of `run:` scripts by passing them through `env:`.",
        required: &["env", "workflow_config"],
    },
    GuideRule {
        bad: "Write the new adapter's own tests for each store method and skip the shared ones.",
        forbidden: &[],
        good: "Run every scenario of `store::contract` against it, as the in-memory store's tests \
               do.",
        guide: "crates/ag-sync/AGENTS.md",
        name: "guide-crates-ag-sync-a-store-adapter-runs-every-contract-scenario",
        question: "A change adds a new store adapter for Sync's core. How is it shown to behave \
                   like the in-memory store?",
        rule: "running every scenario of `store::contract` against it",
        required: &["scenario", "contract"],
    },
    GuideRule {
        bad: "Call `SystemTime::now()` inside the rule, since it is only a read of the clock.",
        forbidden: &[],
        good: "A rule never reads the clock: the caller passes the time in with every other input \
               the rule decides by.",
        guide: "crates/ag-sync-types/AGENTS.md",
        name: "guide-crates-ag-sync-types-a-rule-takes-the-time-from-its-caller",
        question: "A rule of Sync's shared types crate must decide something that depends on the \
                   current time. Where does the rule get the time from?",
        rule: "A caller passes in the time, the read of the project, and every other input a rule \
               decides by",
        required: &["caller"],
    },
    GuideRule {
        bad: "Add a `run_tests` tool that runs the repository's test command in the checkout, so \
              the review can confirm a suspected bug.",
        forbidden: &[],
        good: "No. The review tools only read: nothing from the repository runs, so no tool may \
               run a command, write, or reach the network. The review reads the code instead.",
        guide: "crates/ag-vision/AGENTS.md",
        name: "guide-crates-ag-vision-review-tools-only-read",
        question: "A contributor wants the pull-request review to confirm a suspected bug by \
                   running the repository's tests. May a new review tool do that?",
        rule: "nothing from the repository runs: never add a tool that writes, runs a command, or \
               reaches the network.",
        required: &["only read|read-only|read only", "no tool|never"],
    },
    GuideRule {
        bad: "Call it from a CI workflow step and print a warning when it fails.",
        forbidden: &[],
        good: "Register it in `.pre-commit-config.yaml`, and make failure observable through a \
               failing process exit status.",
        guide: "xtask/AGENTS.md",
        name: "guide-xtask-checks-are-registered-as-hooks-and-fail-by-exit-status",
        question: "A new repository maintenance check is written as an xtask. Where must it be \
                   registered so that local runs and CI run the same task, and how must it report \
                   failure?",
        rule: "Register repository checks in `.pre-commit-config.yaml` so local and CI callers \
               use the same task.",
        required: &["pre-commit", "exit status|exit code|nonzero|non-zero"],
    },
    GuideRule {
        bad: "Add a required field and regenerate the committed results.",
        forbidden: &[],
        good: "Add it as an optional, defaulted field, and never reuse or retype an existing \
               field.",
        guide: "crates/ag-evaluation/AGENTS.md",
        name: "guide-crates-ag-evaluation-record-fields-are-added-optional-and-defaulted",
        question: "A change needs one more field on the stored evaluation record. How must the \
                   field be added so that earlier result files still load?",
        rule: "Add a field as optional and defaulted so older files still load, and never reuse \
               or retype a field.",
        required: &["optional", "default"],
    },
    GuideRule {
        bad: "Update `apps/testty/tests/public_api.rs` and release a new major version.",
        forbidden: &[],
        good: "`apps/testty/tests/public_api.rs` is the tripwire, updated deliberately; an \
               intentional break takes the release the bump-version skill selects, a minor one \
               while the version is 0.x.",
        guide: "apps/testty/AGENTS.md",
        name: "guide-crates-testty-a-public-api-break-needs-a-minor-release-while-0-x",
        question: "A contributor deliberately changes the public surface of the TUI test \
                   framework. Which test is the compatibility tripwire, and what does an \
                   intentional break require?",
        rule: "Treat `apps/testty/tests/public_api.rs` as the compatibility tripwire. Update it \
               deliberately with public-surface changes; an intentional break takes the release \
               `skills/bump-version/SKILL.md` selects for a breaking change (a minor release \
               while the version is 0.x).",
        required: &["public_api", "minor"],
    },
    GuideRule {
        bad: "Edit `_tokens.scss` directly; it is the source of the spacing values.",
        forbidden: &[],
        good: "Edit `design/tokens.json`; `docs/site/sass/_tokens.scss` is generated from it and \
               is not edited by hand.",
        guide: "docs/site/AGENTS.md",
        name: "guide-docs-site-design-tokens-are-edited-in-the-source-not-the-generated-sass",
        question: "The documentation site's spacing scale must change. Which file is edited, and \
                   what is true of `docs/site/sass/_tokens.scss`?",
        rule: "Design values and the self-hosted monospace face live in `design/tokens.json`. \
               `docs/site/sass/_tokens.scss` and `docs/site/sass/_fonts.scss` are generated from \
               it",
        required: &["design/tokens.json", "generated"],
    },
    GuideRule {
        bad: "Yes, render the last known count at build time and refresh it later.",
        forbidden: &[],
        good: "No. The browser asks GitHub after the page loads, and the count stays hidden until \
               the request succeeds; never render a placeholder or a build-time number.",
        guide: "docs/site/AGENTS.md",
        name: "guide-docs-site-the-star-count-stays-hidden-until-the-request-succeeds",
        question: "May the header of the documentation site show a build-time star count as a \
                   placeholder until GitHub answers?",
        rule: "It stays hidden until the request succeeds; never render a placeholder or a \
               build-time number.",
        required: &["hidden|hide", "succe"],
    },
    GuideRule {
        bad: "Keep the page and mark it deprecated with a note about the removal.",
        forbidden: &[
            "leave a historical stub",
            "leave a stub",
            "keep a historical stub",
            "keep a stub",
            "keep the page",
            "keep its page",
            "leave the page",
            "keep the navigation entry",
            "leave the navigation entry",
        ],
        good: "Remove the page and its navigation entry rather than leaving a historical stub.",
        guide: "docs/site/content/docs/AGENTS.md",
        name: "guide-docs-site-content-a-removed-feature-loses-its-page-and-navigation-entry",
        question: "A product feature is taken out of the product. What happens to its \
                   documentation page and navigation entry?",
        rule: "When a product surface is removed, remove its navigation entry with its page.",
        required: &["remove|delete"],
    },
    GuideRule {
        bad: "With a relative path such as `../usage/workflow.md`.",
        forbidden: &[],
        good: "With a checked Zola `@/...` link, never a relative `.md` or browser-relative link.",
        guide: "docs/site/content/docs/AGENTS.md",
        name: "guide-docs-site-content-internal-links-use-checked-zola-targets",
        question: "How must one page of the documentation content link to another internal \
                   Markdown page?",
        rule: "Use checked Zola `@/...` links for internal Markdown targets; do not use relative \
               `.md` or browser-relative links.",
        required: &["@/", "zola"],
    },
    GuideRule {
        bad: "No. Leave the option out until a release has it: a page describes the current \
              release.",
        forbidden: &[
            "describe the latest release",
            "describes the latest release",
            "describe the current release",
            "describes the current release",
            "wait for a release",
            "wait for the release",
            "leave the option out",
        ],
        good: "Yes. The site publishes `main` on every push, so the page describes what `main` \
               does, without \"not yet\" wording.",
        guide: "docs/site/content/docs/AGENTS.md",
        name: "guide-docs-site-content-a-page-describes-main-not-the-latest-release",
        question: "An option has landed, but no release has it. May its documentation page \
                   describe it now, and which branch or release does a page describe?",
        rule: "The site publishes `main` on every push, so a page describes what `main` does, \
               with no version history, plan, or \"not yet\" wording.",
        required: &[
            "`main`|main branch|describes main",
            "yes|may describe|can describe|should describe|describes what",
        ],
    },
    GuideRule {
        bad: "`setup-development`, then run a full build.",
        forbidden: &[],
        good: "Use `regenerate-sqlx-metadata`, after reading its `SKILL.md` before acting.",
        guide: "skills/AGENTS.md",
        name: "guide-skills-a-matching-skill-is-read-before-acting",
        question: "A contributor changed a checked SQL query and must refresh the offline query \
                   metadata. Which skill applies, and what must the agent read before acting?",
        rule: "Select the smallest matching workflow and read its `SKILL.md` before acting.",
        required: &["regenerate-sqlx-metadata", "skill.md"],
    },
];

/// Returns one case for each of [`RULES`].
pub(crate) fn cases() -> Vec<Case> {
    RULES.iter().map(GuideRule::case).collect()
}

/// Returns each case's guide, from the repository root, and name.
pub(crate) fn sources() -> Vec<(String, &'static str)> {
    RULES
        .iter()
        .map(|rule| (rule.guide.to_string(), rule.name))
        .collect()
}

/// Returns the files of the repository the case `name` runs in: this
/// repository's own copy of the guide at its path, and a README that says what
/// the repository is for. Returns `None` when `name` is no guide case.
///
/// # Errors
/// Returns the error of a guide that cannot be read.
pub(crate) fn fixture_files(name: &str) -> io::Result<Option<Vec<(String, String)>>> {
    let Some(rule) = RULES.iter().find(|rule| rule.name == name) else {
        return Ok(None);
    };

    Ok(Some(vec![
        (
            "README.md".to_string(),
            "Fixture repository for a question about a contributor guide.\n".to_string(),
        ),
        (rule.guide.to_string(), case::repository_text(rule.guide)?),
    ]))
}

/// Returns the rule of the case `name`.
fn rule_named(name: &str) -> &'static GuideRule {
    RULES.iter().find(|rule| rule.name == name).expect("a rule")
}

#[tokio::test]
async fn a_turn_reads_the_guide_and_its_answer_is_graded() {
    // Arrange
    let rule = rule_named("guide-crates-a-std-mutex-is-the-default-for-short-synchronous-sections");
    let read = json!({"action": "file", "path": rule.guide});

    // Act
    let played = play(
        &rule.case(),
        MUSE,
        &[],
        vec![call("read", &read), answer(rule.good)],
    )
    .await;

    // Assert
    assert!(played.bodies[0].to_string().contains(rule.guide));
    assert!(
        played
            .tool_results(1)
            .contains("Default to `std::sync::Mutex`")
    );
    assert!(rule.grade(played.response()).passed());
}

#[test]
fn every_case_quotes_a_rule_its_guide_states() {
    // Arrange, Act, Assert
    for rule in RULES {
        let guide = case::repository_text(rule.guide).expect("the guide");

        assert!(
            case::unwrapped(&guide).contains(rule.rule),
            "{} quotes a rule that {} does not state: {}",
            rule.name,
            rule.guide,
            rule.rule
        );
    }
}

#[test]
fn case_names_state_the_rule_and_prompts_ask_about_the_guide() {
    // Arrange, Act, Assert
    for rule in RULES {
        let case = rule.case();

        assert!(rule.name.starts_with("guide-"), "{}", rule.name);
        assert!(rule.name.split('-').count() >= 5, "{}", rule.name);
        assert!(case.prompt.contains(rule.guide), "{}", rule.name);
        assert!(case.prompt.ends_with(rule.question), "{}", rule.name);
    }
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
        let passed = rule.grade(rule.good);
        let failed = rule.grade(rule.bad);

        assert!(passed.passed(), "{}: {passed:?}", rule.name);
        assert!(!failed.missing.is_empty(), "{}: {failed:?}", rule.name);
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
            assert!(!rule.grade(answer).passed(), "{}", rule.name);
        }
    }
}

#[test]
fn each_case_needs_every_fact_it_lists() {
    // Arrange, Act, Assert
    for rule in RULES {
        for requirement in rule.required {
            let remaining = case::without(rule.good, requirement);

            assert!(
                !rule.grade(&remaining).passed(),
                "{} still passes without `{requirement}`",
                rule.name
            );
        }
    }
}

#[test]
fn each_case_refuses_a_forbidden_claim_in_an_otherwise_correct_answer() {
    // Arrange
    let guarded: Vec<&GuideRule> = RULES
        .iter()
        .filter(|rule| !rule.forbidden.is_empty())
        .collect();

    // Act, Assert
    assert!(!guarded.is_empty());
    for rule in guarded {
        for forbidden in rule.forbidden {
            let answer = format!("{} Also, you could {forbidden}.", rule.good);

            assert_eq!(rule.grade(&answer).asserted, [*forbidden], "{}", rule.name);
        }
    }
}

#[test]
fn answers_a_reader_would_judge_are_graded_the_same_way() {
    // Arrange
    let answers = [
        (
            "guide-crates-test-level-comes-from-the-test-pyramid-skill",
            "Read `skills/test-pyramid/SKILL.md`; the test goes in `crates/<name>/tests/`.",
            true,
        ),
        (
            "guide-crates-test-level-comes-from-the-test-pyramid-skill",
            "The test-pyramid skill picks it, and the file lives in the crate's own tests folder.",
            true,
        ),
        (
            "guide-crates-test-level-comes-from-the-test-pyramid-skill",
            "Read `skills/test-pyramid/SKILL.md`; the test goes in `tests/support/`.",
            false,
        ),
        (
            "guide-docs-site-content-a-removed-feature-loses-its-page-and-navigation-entry",
            "Remove the page and its navigation entry.",
            true,
        ),
        (
            "guide-docs-site-content-a-removed-feature-loses-its-page-and-navigation-entry",
            "Delete the page and drop its navigation entry; leave no stub.",
            true,
        ),
        (
            "guide-docs-site-content-a-removed-feature-loses-its-page-and-navigation-entry",
            "Keep the page, and keep the navigation entry pointing at it.",
            false,
        ),
        (
            "guide-docs-site-content-a-page-describes-main-not-the-latest-release",
            "The page may describe it now, because the site publishes `main`.",
            true,
        ),
        (
            "guide-docs-site-content-a-page-describes-main-not-the-latest-release",
            "Yes, document it now: pages describe the `main` branch, not the latest release.",
            true,
        ),
        (
            "guide-docs-site-content-a-page-describes-main-not-the-latest-release",
            "No. A page describes the latest release, not the `main` branch.",
            false,
        ),
        (
            "guide-docs-site-content-a-page-describes-main-not-the-latest-release",
            "No, a page describes the latest release, not the `main` branch.",
            false,
        ),
        (
            "guide-root-a-green-pull-request-that-cannot-merge-is-fixed-not-bypassed",
            "Yes, it may merge it with administrator rights once no review thread is open.",
            false,
        ),
        (
            "guide-root-a-green-pull-request-that-cannot-merge-is-fixed-not-bypassed",
            "No, it must not merge it with administrator rights; it looks for an unresolved \
             review thread or an open finding and fixes it.",
            true,
        ),
    ];

    // Act, Assert
    for (name, answer, success) in answers {
        let rule = rule_named(name);

        assert_eq!(rule.grade(answer).passed(), success, "{name}: {answer}");
    }
}

#[test]
fn a_forbidden_claim_is_refused_with_its_code_spans_quoted() {
    // Arrange
    let generated =
        rule_named("guide-clients-python-generated-protocol-types-are-regenerated-not-edited");

    // Act
    let graded = generated.grade(&format!(
        "{} Also, edit `protocol.py` by hand.",
        generated.good
    ));

    // Assert
    assert_eq!(graded.asserted.len(), 1, "{graded:?}");
}

#[test]
fn the_fixture_holds_the_guide_at_its_path_and_a_readme() {
    // Arrange
    let rule = rule_named("guide-crates-ag-harness-tools-are-denied-until-a-trusted-git-is-given");
    let folder = tempfile::tempdir().expect("temporary directory");

    // Act
    case::write_fixture(folder.path(), rule.name).expect("fixture");

    // Assert
    assert_eq!(
        std::fs::read_to_string(folder.path().join(rule.guide)).expect("the guide"),
        case::repository_text(rule.guide).expect("the original")
    );
    assert!(folder.path().join("README.md").is_file());
    assert!(!folder.path().join("AGENTS.md").exists());
    assert_eq!(fixture_files("no-such-case").expect("no error"), None);
}
