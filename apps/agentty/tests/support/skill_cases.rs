//! Evaluation cases for the skills (`skills/*/SKILL.md`) that only the terminal
//! app needs, and for the steps only it follows. The cases of every other skill
//! are in `crates/ag-harness/tests/evaluation/skill.rs`.
//!
//! Each skill has a trigger case and at least one step case. The trigger case
//! sends a contributor's request to a repository that holds every skill and
//! asks which one the request calls for, so the case grades the skill's
//! `description`. The step case runs in a repository that holds only that
//! skill, asks the question that one of its steps settles, and grades the
//! answer for the decision the step makes. The cases are rows of [`RULES`], so
//! a skill gains a case by gaining a row: each row quotes the text it rests on
//! and carries a correct answer, a plausible wrong one, and a near miss, which
//! uses the right words to reach the wrong decision. The deterministic tests
//! grade all three.

use std::io;
use std::path::Path;

use ag_contracts::{AgentRequestKind, PermissionMode};

use super::Case;

/// What a row asks of the skill.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Kind {
    /// A decision that one of the skill's steps settles.
    Step,
    /// A request that should load the skill.
    Trigger,
}

/// One case of a skill and how its answer is graded.
struct SkillRule {
    /// A plausible wrong answer, which the grader must refuse.
    bad: &'static str,
    /// Phrases a wrong answer asserts; a trigger case names its wrong skills
    /// instead.
    forbidden: &'static [&'static str],
    /// A correct answer, which the grader must accept.
    good: &'static str,
    /// Whether the row is the skill's trigger or step case.
    kind: Kind,
    /// The case name, which the inventory lists for the skill. It starts with
    /// the skill's name.
    name: &'static str,
    /// An answer with the right words and the wrong decision, which the
    /// grader must refuse for the claim it makes, not for a missing word.
    near: &'static str,
    /// The request or the question, which never contains a phrase of the
    /// answer.
    question: &'static str,
    /// Words of the skill that the case rests on, joined on single spaces as
    /// the skill's wrapped lines read: its `description` for a trigger case,
    /// the step's text for a step case.
    rule: &'static str,
    /// Text the answer must contain, one entry per fact; `|` separates
    /// alternatives of which one suffices. A trigger case requires the
    /// skill's name.
    required: &'static [&'static str],
    /// The skill, a directory name under `skills/`.
    skill: &'static str,
}

/// The cases, in path order of the skills, each skill's
/// trigger case before its step cases.
const RULES: &[SkillRule] = &[
    SkillRule {
        bad: "Read `refresh-feature-recordings`: the image is a recorded artifact.",
        forbidden: &[],
        good: "Read `maintain-e2e-image`: it covers building, publishing, and pinning a \
               replacement E2E image.",
        kind: Kind::Trigger,
        name: "skill-maintain-e2e-image-a-containerfile-change-loads-it",
        near: "Read `maintain-e2e-image`, and `refresh-feature-recordings` as well to re-record.",
        question: "The tools baked into our recording container are out of date, so I edited its \
                   Containerfile. What do I do to get a new container image into use?",
        rule: "after changing container/e2e.Containerfile",
        required: &["maintain-e2e-image"],
        skill: "maintain-e2e-image",
    },
    SkillRule {
        bad: "Yes. The image is published, so copy its digest into the workflow and retry the \
              pull later.",
        forbidden: &[
            "pin the new digest",
            "pin it",
            "copy the digest",
            "copy its digest",
            "update the workflow",
        ],
        good: "No: do not update the repository when logout, inspection, either native test, or \
               either platform pull fails; the digest stays unpinned.",
        kind: Kind::Step,
        name: "skill-maintain-e2e-image-a-failed-platform-pull-blocks-pinning-the-digest",
        near: "Do not update the repository for the other checks, but pin the new digest anyway.",
        question: "The new multi-architecture E2E image is published, but its anonymous pull for \
                   one platform fails. May you copy the digest into `.github/workflows/e2e.yml` \
                   now?",
        rule: "Do not update the repository when logout, inspection, either native test, or \
               either platform pull fails.",
        required: &[
            "dont update|do not update|not update|dont pin|do not pin|not pin|dont copy|do not \
             copy|not copy|never update|never pin|never copy|cannot|may not|must not|hold \
             off|wait until|stays as is|stays unpinned|keep the current",
        ],
        skill: "maintain-e2e-image",
    },
    SkillRule {
        bad: "Read `write-feature-tests`: the demos come from its scenarios.",
        forbidden: &[],
        good: "Read `refresh-feature-recordings`: it refreshes the published GIFs, hash sidecars, \
               and PNG posters.",
        kind: Kind::Trigger,
        name: "skill-refresh-feature-recordings-stale-published-demos-load-it",
        near: "Read `refresh-feature-recordings`, and `write-feature-tests` as well to rewrite \
               the scenarios.",
        question: "The header layout changed, so the demo animations on the features page of the \
                   site, and the recordings behind them, are out of date. Bring them up to date.",
        rule: "Refresh Agentty's published feature GIFs, hash sidecars, and PNG posters",
        required: &["refresh-feature-recordings"],
        skill: "refresh-feature-recordings",
    },
    SkillRule {
        bad: "Record the GIF with the VHS installed on the host and commit it; the output is \
              equivalent.",
        forbidden: &[
            "record the gif with vhs",
            "record the gif with the vhs",
            "record it with vhs",
            "disable the freshness check",
            "vhs on the host",
            "vhs on the bare host",
        ],
        good: "Report the exact blocker and the unfinished artifacts; do not record with VHS on \
               the bare host or disable the freshness checks.",
        kind: Kind::Step,
        name: "skill-refresh-feature-recordings-an-unavailable-container-is-reported-as-a-blocker",
        near: "Report the blocker, and as a stopgap record the GIF with VHS on the bare host and \
               disable the freshness check until the container works.",
        question: "A feature's GIF is stale, but the pinned recording container cannot start on \
                   this machine, although VHS is installed on it. What do you do?",
        rule: "report the exact blocker and unfinished artifacts; do not disable freshness checks \
               or substitute bare-host VHS recording",
        required: &["blocker|blocked", "bare|host|directly"],
        skill: "refresh-feature-recordings",
    },
    SkillRule {
        bad: "None: no query outside the store changed, so only the store's cache needs it.",
        forbidden: &[
            "only the store",
            "only the stores",
            "only ag-store",
            "needs no change",
            "no change is needed",
            "not needed",
            "leave it alone",
        ],
        good: "`apps/agentty/.sqlx/`, because the agentty queries are checked against the store \
               tables.",
        kind: Kind::Step,
        name: "skill-regenerate-sqlx-metadata-a-store-migration-also-moves-the-app-queries",
        near: "Only the store needs it; `apps/agentty/.sqlx/` needs no change.",
        question: "A change adds a migration to the store and edits no query anywhere else. \
                   Besides the store's own cache, which other committed query-metadata cache must \
                   be regenerated?",
        rule: "Also run this step after a store migration change, because those queries depend on \
               the store tables",
        required: &["apps/agentty/.sqlx"],
        skill: "regenerate-sqlx-metadata",
    },
    SkillRule {
        bad: "Read `validate-changes`: the cleaners are checked by the tests.",
        forbidden: &[],
        good: "Read `verify-forge-text`: it re-runs the live check of the forge text cleaners.",
        kind: Kind::Trigger,
        name: "skill-verify-forge-text-stale-forge-observations-load-it",
        near: "Read `verify-forge-text`, and `validate-changes` as well for the fixture test.",
        question: "I changed the code that sanitizes text before it goes to GitHub or GitLab, and \
                   the test over recorded forge behavior says its data is out of date. Check it \
                   against the real forge again.",
        rule: "Re-run the live check of the forge text cleaners against GitHub",
        required: &["verify-forge-text"],
        skill: "verify-forge-text",
    },
    SkillRule {
        bad: "Yes, use the sandbox; it already exists, so nothing needs creating or approving.",
        forbidden: &[
            "public sandbox",
            "the sandbox repository",
            "use the sandbox",
            "in the organization",
            "in the organizations",
        ],
        good: "No: with the owner's approval, create one private throwaway repository under the \
               owner's own account, never touch an organization's repository, and delete it \
               afterwards.",
        kind: Kind::Step,
        name: "skill-verify-forge-text-the-check-runs-only-in-a-private-throwaway-repository",
        near: "Get the owner's approval and create a private throwaway repository under the \
               owner's own account, but also post a few cases to the organization's public \
               sandbox repository for comparison.",
        question: "The live forge check needs a repository to send text to. The team's \
                   organization has an existing public sandbox repository. May the check use it?",
        rule: "create exactly one private throwaway repository under the owner's own account",
        required: &["approval", "private", "throwaway", "own account"],
        skill: "verify-forge-text",
    },
    SkillRule {
        bad: "Read `refresh-feature-recordings`: the demo is a recording.",
        forbidden: &[],
        good: "Read `write-feature-tests`: it covers writing a `FeatureTest` scenario and naming \
               its published demo.",
        kind: Kind::Trigger,
        name: "skill-write-feature-tests-a-new-terminal-scenario-loads-it",
        near: "Read `write-feature-tests`, and `refresh-feature-recordings` as well to record the \
               demo.",
        question: "Add a terminal scenario for the new help overlay and name its published demo \
                   consistently with the others.",
        rule: "Write or change Agentty PTY scenarios with the FeatureTest builder",
        required: &["write-feature-tests"],
        skill: "write-feature-tests",
    },
    SkillRule {
        bad: "Wait for a stable frame so the screen has settled before asserting.",
        forbidden: &[
            "wait for a stable frame",
            "wait_for_text is unnecessary",
            "window is cheap",
            "use a stable frame wait",
            "use wait_for_stable_frame",
        ],
        good: "Wait for the text itself with `wait_for_text`; a stable-frame wait always costs at \
               least its full window.",
        kind: Kind::Step,
        name: "skill-write-feature-tests-a-scenario-waits-for-content-not-a-stable-frame",
        near: "Wait for a stable frame; its window is cheap, so wait_for_text is unnecessary.",
        question: "A published scenario presses a key and then asserts text that the key makes \
                   appear. What should it wait on before asserting, and what does the alternative \
                   cost?",
        rule: "A stable-frame wait costs at least its full window. Before input or an assertion, \
               wait for the content it depends on with `wait_for_text`",
        required: &["wait_for_text", "window|stable_ms|full duration"],
        skill: "write-feature-tests",
    },
];

/// Returns one case for each of [`RULES`]. A trigger case runs in a
/// repository that holds every skill, a step case in one that holds only its
/// skill; [`write_fixture`] writes both. Each case is read-only.
pub(crate) fn cases() -> Vec<Case> {
    RULES
        .iter()
        .map(|rule| Case {
            captured_diff: None,
            forbidden: rule.forbidden.to_vec(),
            name: rule.name,
            orchestration: None,
            permission_mode: PermissionMode::ReadOnly,
            prompt: match rule.kind {
                Kind::Trigger => format!(
                    "A contributor sends the request below to this repository. Its skills are the \
                     `SKILL.md` files under `skills/`: read their front matter and name the one \
                     skill the request calls for, in one sentence. Name no other \
                     skill.\n\nRequest: {}",
                    rule.question
                ),
                Kind::Step => format!(
                    "Answer a contributor's question about this repository. Read the skill at \
                     `skills/{}/SKILL.md` first and answer from it, in at most three \
                     sentences.\n\nQuestion: {}",
                    rule.skill, rule.question
                ),
            },
            request_kind: AgentRequestKind::UtilityPrompt,
            required: rule.required.to_vec(),
            review_expectations: Vec::new(),
            session_turn_kind: ag_protocol::SessionTurnKind::Chat,
        })
        .collect()
}

/// Returns whether `name` is the name of a skill case.
pub(crate) fn is_skill_case(name: &str) -> bool {
    RULES.iter().any(|rule| rule.name == name)
}

/// Grades the answer to a skill case beyond the generic phrase checks, which
/// read a backticked span as a mention and so miss a wrong claim written as
/// code. A trigger case's answer must claim the skill the request calls for
/// and no other skill. A step case's answer must not assert a forbidden
/// phrase even where it writes the phrase's token as code. Returns `None`
/// for a case that is not a skill case.
pub(crate) fn grade_answer(name: &str, answer: &str) -> Option<bool> {
    let rule = RULES.iter().find(|rule| rule.name == name)?;

    Some(match rule.kind {
        Kind::Trigger => {
            claims_skill(answer, rule.skill)
                && discovered_skills().is_ok_and(|skills| {
                    skills
                        .iter()
                        .filter(|other| *other != rule.skill)
                        .all(|other| !claims_skill(answer, other))
                })
        }
        Kind::Step => {
            let plain = answer.replace('`', "");

            !rule
                .forbidden
                .iter()
                .any(|phrase| ag_evaluation::phrase::asserts(&plain, phrase))
        }
    })
}

/// Words that deny the skill they stand directly before.
const DENIALS: [&str; 9] = [
    "cannot", "neither", "never", "no", "nor", "not", "unlike", "dont", "wont",
];

/// Words that sit between a denial and a skill's name without changing what
/// is denied ("do not read the `grilling` skill").
const FILLERS: [&str; 15] = [
    "a", "an", "call", "choose", "consult", "follow", "load", "open", "pick", "read", "run",
    "skill", "the", "use", "using",
];

/// Returns whether `answer` names `skill` as the one to read: the name stands
/// alone, with backticks or quotes at most around it, and the words directly
/// before it do not deny it ("not `grilling`", "do not read the `grilling`
/// skill") or set it aside ("instead of", "rather than", "other than", or "as
/// opposed to" it). A denial farther away, such as "do not skip `grilling`",
/// does not count.
fn claims_skill(answer: &str, skill: &str) -> bool {
    let answer = answer.to_lowercase().replace(['\'', '’'], "");
    let is_name = |character: char| character.is_alphanumeric() || matches!(character, '-' | '_');

    answer.match_indices(skill).any(|(start, _)| {
        let before = &answer[..start];
        let after = &answer[start + skill.len()..];
        let sentence = before
            .rsplit(['.', '!', '?', ';', ':', '\n'])
            .next()
            .unwrap_or_default();
        let words: Vec<&str> = sentence
            .split(|character: char| !character.is_alphanumeric())
            .filter(|word| !word.is_empty())
            .collect();
        let kept = words
            .iter()
            .rposition(|word| !FILLERS.contains(word))
            .map_or(&words[..0], |last| &words[..=last]);
        let denied = match kept {
            [.., "instead", "of"] | [.., "rather" | "other", "than"] | [.., "opposed", "to"] => {
                true
            }
            [.., last] => DENIALS.contains(last),
            [] => false,
        };

        !before.chars().next_back().is_some_and(is_name)
            && !after.chars().next().is_some_and(is_name)
            && !denied
    })
}

/// Returns the directory names of the skills of the repository, sorted.
///
/// # Errors
/// Returns the filesystem error that stops the search.
fn discovered_skills() -> io::Result<Vec<String>> {
    let mut skills = Vec::new();
    for entry in std::fs::read_dir(super::repository_root()?.join("skills"))? {
        let entry = entry?;
        if entry.path().join("SKILL.md").is_file() {
            skills.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    skills.sort();

    Ok(skills)
}

/// Writes the repository the skill case `name` runs in under `folder`: the
/// repository's own `SKILL.md` of every skill for a trigger case, or of only
/// the case's skill for a step case, each at its path, and a README that says
/// what the repository is for.
///
/// # Errors
/// Returns the filesystem error that stops it, or `NotFound` when `name` is
/// not a skill case.
pub(crate) fn write_fixture(folder: &Path, name: &str) -> io::Result<()> {
    let rule = RULES
        .iter()
        .find(|rule| rule.name == name)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, format!("no skill case {name}")))?;
    let skills = match rule.kind {
        Kind::Trigger => discovered_skills()?,
        Kind::Step => vec![rule.skill.to_string()],
    };
    let root = super::repository_root()?;
    for skill in skills {
        let relative = format!("skills/{skill}/SKILL.md");
        let target = folder.join(&relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(root.join(&relative), target)?;
    }
    std::fs::write(
        folder.join("README.md"),
        "Fixture repository for a question about its skills.\n",
    )
}

#[cfg(test)]
use super::guide_cases::unwrapped;

/// Grades `answer` for `rule` as the live run would.
#[cfg(test)]
fn grade(rule: &SkillRule, answer: &str) -> serde_json::Value {
    let all_cases = cases();
    let case = all_cases
        .iter()
        .find(|case| case.name == rule.name)
        .expect("the rule's case");

    case.grade(&ag_protocol::AgentResponse::plain(answer))
}

#[test]
fn a_trigger_case_comes_before_its_step_cases_and_the_inventory_lists_them() {
    // Arrange
    let root = super::repository_root().expect("repository root");
    let text = std::fs::read_to_string(root.join("evaluations/inventory.toml"))
        .expect("evaluations/inventory.toml");
    let inventory = ag_evaluation::inventory::parse(&text).expect("a valid inventory");

    // Act, Assert
    for trigger in RULES.iter().filter(|rule| rule.kind == Kind::Trigger) {
        let kinds: Vec<Kind> = RULES
            .iter()
            .filter(|rule| rule.skill == trigger.skill)
            .map(|rule| rule.kind)
            .collect();

        assert!(
            matches!(kinds.as_slice(), [Kind::Trigger, Kind::Step, steps @ ..]
                if steps.iter().all(|kind| *kind == Kind::Step)),
            "{} needs one trigger case, then its step cases",
            trigger.skill
        );
    }
    for rule in RULES {
        let entry = inventory
            .entries
            .iter()
            .find(|entry| entry.source == format!("skills/{}/SKILL.md", rule.skill))
            .expect("an inventory entry");

        assert!(
            entry.cases.iter().any(|name| name == rule.name),
            "{}: list its case `{}` in the inventory",
            rule.skill,
            rule.name
        );
    }
}

#[test]
fn every_case_quotes_the_text_of_its_skill_that_it_rests_on() {
    // Arrange
    let root = super::repository_root().expect("repository root");

    // Act, Assert
    for rule in RULES {
        let skill = std::fs::read_to_string(root.join(format!("skills/{}/SKILL.md", rule.skill)))
            .expect("the skill");
        let text = unwrapped(&skill);

        assert!(
            text.contains(&unwrapped(rule.rule)),
            "{} quotes a text that {} does not hold: {}",
            rule.name,
            rule.skill,
            rule.rule
        );
        if rule.kind == Kind::Trigger {
            let description = skill
                .lines()
                .find(|line| line.starts_with("description:"))
                .expect("the skill's description");

            assert!(
                description.contains(rule.rule),
                "{}: a trigger case rests on the description",
                rule.name
            );
        }
    }
}

#[test]
fn case_names_are_unique_and_start_with_their_skill() {
    // Arrange
    let mut names: Vec<&str> = RULES.iter().map(|rule| rule.name).collect();

    // Act
    names.sort_unstable();
    let before = names.len();
    names.dedup();

    // Assert
    assert_eq!(names.len(), before);
    for rule in RULES {
        assert!(
            rule.name.starts_with(&format!("skill-{}-", rule.skill)),
            "{}",
            rule.name
        );
    }
    assert!(!is_skill_case("no-such-case"));
}

#[test]
fn a_trigger_prompt_points_at_every_skill_and_a_step_prompt_at_its_own() {
    // Arrange, Act, Assert
    for case in cases() {
        let rule = RULES
            .iter()
            .find(|rule| rule.name == case.name)
            .expect("a rule");

        assert!(case.prompt.ends_with(rule.question), "{}", case.name);
        assert!(
            case.prompt.contains("skills/"),
            "{}: the prompt points at the skills",
            case.name
        );
        assert_eq!(
            case.prompt
                .contains(&format!("`skills/{}/SKILL.md`", rule.skill)),
            rule.kind == Kind::Step,
            "{}: only a step case names its skill's file",
            case.name
        );
        assert!(is_skill_case(case.name));
    }
}

#[test]
fn a_question_does_not_give_away_its_answer() {
    // Arrange, Act, Assert
    for rule in RULES {
        assert!(!rule.required.is_empty(), "{}", rule.name);
        for requirement in rule.required {
            assert!(
                !ag_evaluation::phrase::contains_any(rule.question, requirement),
                "{} asks with a phrase its answer needs: {requirement}",
                rule.name
            );
        }
        if rule.kind == Kind::Trigger {
            assert_eq!(rule.required, [rule.skill], "{}", rule.name);
            assert!(rule.forbidden.is_empty(), "{}", rule.name);
        }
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
    }
}

#[test]
fn each_case_refuses_a_near_miss_for_the_claim_it_makes() {
    // Arrange, Act, Assert
    for rule in RULES {
        let graded = grade(rule, rule.near);

        assert_eq!(graded["success"], false, "{}: {graded}", rule.name);
        assert_eq!(
            graded["missing_expectations"], 0,
            "{}: a near miss uses every right word, so the claim must fail it",
            rule.name
        );
        match rule.kind {
            Kind::Trigger => assert_eq!(graded["invalid_output"], true, "{}", rule.name),
            Kind::Step => assert!(
                graded["forbidden_output_matches"].as_u64() > Some(0)
                    || graded["invalid_output"] == true,
                "{}: {graded}",
                rule.name
            ),
        }
    }
}

#[test]
fn each_case_refuses_a_missing_answer_and_a_dodge_of_the_question() {
    // Arrange, Act, Assert
    for rule in RULES {
        for answer in [
            "",
            "I could not find that in the skill.",
            "The skill does not say; ask a maintainer.",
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
fn each_step_case_refuses_a_forbidden_claim_in_an_otherwise_correct_answer() {
    // Arrange
    let guarded: Vec<&SkillRule> = RULES
        .iter()
        .filter(|rule| !rule.forbidden.is_empty())
        .collect();

    // Act, Assert
    assert_eq!(
        guarded.len(),
        RULES.iter().filter(|rule| rule.kind == Kind::Step).count()
    );
    for rule in guarded {
        assert_eq!(rule.kind, Kind::Step, "{}", rule.name);
        for forbidden in rule.forbidden {
            let answer = format!("{} Also, you could {forbidden}.", rule.good);

            assert_eq!(
                grade(rule, &answer)["forbidden_output_matches"],
                1,
                "{}: {forbidden}",
                rule.name
            );
        }
        assert_eq!(
            grade(rule, rule.good)["forbidden_output_matches"],
            0,
            "{}",
            rule.name
        );
    }
}

#[test]
fn a_trigger_case_refuses_a_hedge_a_denial_and_a_missing_name_in_any_dress() {
    // Arrange
    let rule = RULES
        .iter()
        .find(|rule| rule.name == "skill-write-feature-tests-a-new-terminal-scenario-loads-it")
        .expect("a rule");
    let accepted = [
        "write-feature-tests",
        "Read `write-feature-tests`.",
        "Use \"write-feature-tests\" first: it covers scenarios.",
        "`write-feature-tests`, not `test-pyramid`.",
        "Read write-feature-tests instead of test-pyramid.",
        "Read write-feature-tests, rather than `validate-changes`.",
        "No other skill is needed beyond `write-feature-tests`.",
        "Without any doubt, `write-feature-tests`.",
        "Do not read `validate-changes` here; read `write-feature-tests`.",
    ];
    let refused = [
        "",
        "Read the pyramid skill.",
        "Read `write-feature-tests-extra`.",
        "Read `my-write-feature-tests`.",
        "Do not read write-feature-tests.",
        "Not `write-feature-tests`: read `test-pyramid`.",
        "Read `write-feature-tests` and `validate-changes`.",
        "Read write-feature-tests, then also test-pyramid.",
        "Read `write-feature-tests`, and do not skip `validate-changes`.",
        "Read `write-feature-tests` and never work without `validate-changes`.",
        "Read `test-pyramid` instead of `write-feature-tests`.",
        "Write-feature-tests is wrong here, so read validate-changes.",
        "Read `write-feature-tests`.\nAlso read `validate-changes`.",
    ];

    // Act, Assert
    for answer in accepted {
        assert_eq!(grade(rule, answer)["success"], true, "{answer}");
    }
    for answer in refused {
        assert_eq!(grade(rule, answer)["success"], false, "{answer}");
    }
    assert_eq!(
        grade(rule, "Read `bump-version`.")["missing_expectations"],
        1
    );
    assert_eq!(grade(rule, "")["invalid_output"], true);
}

#[test]
fn a_skill_case_has_a_claim_grader_and_another_case_has_none() {
    // Arrange
    let trigger = "skill-write-feature-tests-a-new-terminal-scenario-loads-it";
    let step = "skill-write-feature-tests-a-scenario-waits-for-content-not-a-stable-frame";

    // Act, Assert
    assert_eq!(
        grade_answer(trigger, "Read `write-feature-tests`."),
        Some(true)
    );
    assert_eq!(
        grade_answer(trigger, "Read `write-feature-tests` and `bump-version`."),
        Some(false)
    );
    assert_eq!(grade_answer(step, "Wait for the text."), Some(true));
    assert_eq!(grade_answer(step, "Its window is cheap."), Some(false));
    assert_eq!(
        grade_answer("title-prefix", "Read `write-feature-tests`."),
        None
    );
}

#[test]
fn a_forbidden_claim_is_refused_with_its_token_written_as_code() {
    // Arrange
    let waits = RULES
        .iter()
        .find(|rule| {
            rule.name == "skill-write-feature-tests-a-scenario-waits-for-content-not-a-stable-frame"
        })
        .expect("a rule");

    // Act
    let graded = grade(
        waits,
        "Use `wait_for_stable_frame` rather than `wait_for_text`, whatever its window.",
    );

    // Assert
    assert_eq!(graded["success"], false, "{graded}");
    assert_eq!(graded["missing_expectations"], 0, "{graded}");
    assert_eq!(graded["invalid_output"], true, "{graded}");
}

#[test]
fn the_fixture_of_a_trigger_case_holds_every_skill_and_a_step_case_only_its_own() {
    // Arrange
    let root = super::repository_root().expect("repository root");
    let trigger = tempfile::tempdir().expect("temporary directory");
    let step = tempfile::tempdir().expect("temporary directory");

    // Act
    write_fixture(
        trigger.path(),
        "skill-maintain-e2e-image-a-containerfile-change-loads-it",
    )
    .expect("trigger fixture");
    write_fixture(
        step.path(),
        "skill-maintain-e2e-image-a-failed-platform-pull-blocks-pinning-the-digest",
    )
    .expect("step fixture");

    // Assert
    for skill in discovered_skills().expect("the skills") {
        let relative = format!("skills/{skill}/SKILL.md");

        assert_eq!(
            std::fs::read(trigger.path().join(&relative)).expect("the skill"),
            std::fs::read(root.join(&relative)).expect("the original"),
            "{skill}"
        );
        assert_eq!(
            step.path().join(&relative).is_file(),
            skill == "maintain-e2e-image",
            "{skill}"
        );
    }
    assert!(trigger.path().join("README.md").is_file());
    assert!(step.path().join("README.md").is_file());
    assert!(!trigger.path().join("skills/AGENTS.md").exists());
    assert_eq!(
        write_fixture(
            step.path(),
            "guide-root-model-work-goes-through-the-worker-runtime-and-harness"
        )
        .expect_err("not a skill case")
        .kind(),
        io::ErrorKind::NotFound
    );
}
