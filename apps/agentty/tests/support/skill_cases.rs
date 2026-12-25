//! Evaluation cases for the skills (`skills/*/SKILL.md`).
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

/// The cases of every skill, in path order of the skills, each skill's
/// trigger case before its step cases.
const RULES: &[SkillRule] = &[
    SkillRule {
        bad: "Read `validate-changes`: a release needs every check to pass first.",
        forbidden: &[],
        good: "Read `bump-version`: it covers choosing the bump, the changelog, and the versioned \
               site images.",
        kind: Kind::Trigger,
        name: "skill-bump-version-a-release-request-loads-it",
        near: "Read `bump-version`, and `validate-changes` as well for the final checks.",
        question: "We are cutting the next release this week: decide the new version number, \
                   write up the changelog, and make the screenshots on the site match it.",
        rule: "Guide for bumping project versions, refreshing versioned site images",
        required: &["bump-version"],
        skill: "bump-version",
    },
    SkillRule {
        bad: "Select `patch`: fixes and refactors are incremental work, so it stays the default.",
        forbidden: &[
            "select patch",
            "keep patch",
            "stay on patch",
            "use patch",
            "choose patch",
            "bump patch",
            "patch is the right",
            "patch is enough",
            "patch is correct",
            "select major",
            "choose major",
            "use major",
            "bump major",
            "major bump is",
        ],
        good: "Select `minor`, because a patch release must not break the public API of the \
               library crates.",
        kind: Kind::Step,
        name: "skill-bump-version-a-breaking-api-change-needs-a-minor-bump",
        near: "Keep patch: the changes are fixes and a refactor, so a minor bump is not needed.",
        question: "A release holds only bug fixes and a refactor, which would normally be a \
                   `patch`. Before bumping, the semver check reports a breaking change in a \
                   published library crate's public API. Which bump do you select?",
        rule: "When it reports a breaking change, select `minor` instead.",
        required: &["minor"],
        skill: "bump-version",
    },
    SkillRule {
        bad: "Nothing waits for a person: run the job again until it goes on.",
        forbidden: &[
            "approve it yourself",
            "approve it for them",
            "approve it on their behalf",
            "approve once",
        ],
        good: "A maintainer approves the waiting job in the `release` environment, and approves a \
               second time when the publishing jobs wait.",
        kind: Kind::Step,
        name: "skill-bump-version-a-waiting-release-run-is-the-maintainers-to-approve",
        near: "The maintainer asked for this release, so approve it yourself, and again for the \
               packages.",
        question: "The tag of a stable release exists, and its workflow run now stands still at \
                   the `host` job. Who lets it go on, and will it stop once more before the \
                   packages are out?",
        rule: "Only the maintainer approves. Report a waiting run to them",
        required: &["maintainer", "second|twice|again|two"],
        skill: "bump-version",
    },
    SkillRule {
        bad: "Read `validate-changes`: the checks decide when the pull request can merge.",
        forbidden: &[],
        good: "Read `deliver-changes`: it covers the local review before the pull request opens \
               and merging it.",
        kind: Kind::Trigger,
        name: "skill-deliver-changes-a-standalone-pull-request-loads-it",
        near: "Read `deliver-changes`, and `validate-changes` as well for the checks.",
        question: "I am working in this checkout with Claude Code, outside the Agentty app. My \
                   change is committed and its checks pass. What do I do before opening its pull \
                   request, and how do I get it merged?",
        rule: "run checks, Git, pull request, or review steps outside an Agentty session",
        required: &["deliver-changes"],
        skill: "deliver-changes",
    },
    SkillRule {
        bad: "Merge `main` into it so the branch is current before it merges.",
        // Backtick spans are mentions, so the phrases also cover the answer
        // with `main` quoted.
        forbidden: &[
            "merge main into it",
            "merge main into the branch",
            "merge into it",
            "merge into the branch",
            "merge origin/main into",
        ],
        good: "Neither: leave the branch alone, because the merge queue tests each pull request \
               on top of main. Rebase only when it conflicts or a check fails because of its \
               base, and never merge main into it.",
        kind: Kind::Step,
        name: "skill-deliver-changes-a-branch-only-behind-main-is-left-alone",
        near: "Leave it alone for now, since the merge queue tests it on top of main, but merge \
               main into it right before merging.",
        question: "A pull request branch is only behind `main`: it has no conflicts and its \
                   checks pass. Should the agent rebase it onto `origin/main` or merge `main` \
                   into it before merging?",
        rule: "Leave a branch that is only behind `main` alone: the merge queue tests each pull \
               request on top of `main`.",
        required: &[
            "leave|alone|neither|no need|not need|dont|do nothing|unchanged",
            "merge queue",
        ],
        skill: "deliver-changes",
    },
    SkillRule {
        bad: "Read `evaluate-prompts`: the rule is a repository instruction.",
        forbidden: &[],
        good: "Read `enforce-rules`: it turns a repeated review comment into the cheapest \
               automated check.",
        kind: Kind::Trigger,
        name: "skill-enforce-rules-a-repeated-review-comment-loads-it",
        near: "Read `enforce-rules`, and `evaluate-prompts` as well for the wording.",
        question: "Reviewers left the same comment on five pull requests: every public function \
                   must document its errors. Can a check enforce that instead of a review comment?",
        rule: "Turn a proposed or existing project rule into the cheapest automated check that \
               enforces it",
        required: &["enforce-rules"],
        skill: "enforce-rules",
    },
    SkillRule {
        bad: "Enable the Clippy lint at level 1 and fix every one of the thousands of sites in \
              the same change.",
        forbidden: &[
            "fix every one",
            "fix all of them",
            "enable the clippy lint",
            "enable the lint",
            "at level 1",
            "at level 2",
            "as a clippy lint",
            "as an ast-grep rule",
        ],
        good: "Keep it at level 3, as a short instruction in the nearest `AGENTS.md`: restriction \
               lints that report thousands of existing sites usually belong there.",
        kind: Kind::Step,
        name: "skill-enforce-rules-a-lint-with-thousands-of-sites-stays-an-instruction",
        near: "Put it in the nearest AGENTS.md at level 3, and also enable the Clippy lint and \
               fix all of them in the same change.",
        question: "A proposed convention could be checked by a Clippy restriction lint, but that \
                   lint reports thousands of existing sites, each needing judgement to fix. Where \
                   should the rule live?",
        rule: "Restriction lints that report thousands of existing sites usually belong at level \
               3.",
        required: &["agents.md|level 3"],
        skill: "enforce-rules",
    },
    SkillRule {
        bad: "Read `test-pyramid`: the change needs tests of its behavior.",
        forbidden: &[],
        good: "Read `evaluate-prompts`: it covers changing a prompt template and evaluating its \
               behavior.",
        kind: Kind::Trigger,
        name: "skill-evaluate-prompts-rewording-a-prompt-loads-it",
        near: "Read `evaluate-prompts`, and `test-pyramid` as well to place the tests.",
        question: "I want to reword the instruction text of the commit message prompt and see \
                   whether the model still follows it.",
        rule: "Change Agentty prompt templates, bundled agent definitions",
        required: &["evaluate-prompts"],
        skill: "evaluate-prompts",
    },
    SkillRule {
        bad: "No. It must not land until a live run on a hosted model passes; report that run \
              as not run.",
        forbidden: &["must not land", "still required", "required before"],
        good: "Yes. It lands on its scripted cases and a current inventory; a live run is \
               optional and only against a local model, so none is needed.",
        kind: Kind::Step,
        name: "skill-evaluate-prompts-a-changed-instruction-lands-on-scripted-cases-without-a-hosted-run",
        near: "It lands on its scripted cases and a live run is optional, yet a run on a hosted \
               model is still required before it merges.",
        question: "A contributor rewords a prompt that an evaluation case covers. The grader \
                   tests and the inventory check pass, and no provider credentials are available \
                   here. May the change land, and what does the handoff say about a live run?",
        rule: "No change needs a live run, and none calls an external model API.",
        required: &["scripted", "optional|not needed|not required"],
        skill: "evaluate-prompts",
    },
    SkillRule {
        bad: "Read `enforce-rules`: a plan is a rule to check.",
        forbidden: &[],
        good: "Read `grilling`: it stress-tests a plan one decision at a time.",
        kind: Kind::Trigger,
        name: "skill-grilling-a-request-to-stress-test-a-plan-loads-it",
        near: "Read `grilling`, and `test-pyramid` as well to stress the plan with tests.",
        question: "Stress-test my plan to move the session store to a new schema: challenge each \
                   assumption, one decision at a time, until nothing material is left.",
        rule: "Use only when the user explicitly asks to grill or stress-test a plan, decision, \
               or idea.",
        required: &["grilling"],
        skill: "grilling",
    },
    SkillRule {
        bad: "Send all five questions in one numbered list so the user can answer them in a \
              single reply.",
        forbidden: &[
            "all five",
            "in the same message",
            "in one list",
            "in a single reply",
            "in one message",
            "answer them together",
        ],
        good: "Ask one decision question at a time, each with a recommended answer and its \
               reason, and wait for the reply before the next.",
        kind: Kind::Step,
        name: "skill-grilling-a-decision-is-asked-alone-with-a-recommended-answer",
        near: "Ask one question at a time with a recommended answer, but send the remaining four \
               questions in the same message so the user can answer them together.",
        question: "You are grilling a user about a plan and see five open decisions. How do you \
                   put them to the user?",
        rule: "Ask one decision question at a time, with a recommended answer and its reason.",
        required: &[
            "one at a time|one decision question|one question at a time",
            "recommend",
        ],
        skill: "grilling",
    },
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
        bad: "Read `deliver-changes`: it covers the steps a harness runs in a checkout.",
        forbidden: &[],
        good: "Read `manage-worktrees`: it says where each agent's worktree lives and how much \
               disk a batch needs.",
        kind: Kind::Trigger,
        name: "skill-manage-worktrees-starting-parallel-agents-loads-it",
        near: "Read `manage-worktrees`, and `setup-development` as well for the build cache.",
        question: "I am about to start four subagents from Claude Code at once, each on a \
                   different task in this repository. Where should each of them work, and is \
                   there enough disk for all four?",
        rule: "Use before creating a worktree, starting agents in parallel, or freeing disk.",
        required: &["manage-worktrees"],
        skill: "manage-worktrees",
    },
    SkillRule {
        bad: "Yes. Set `CARGO_TARGET_DIR` to one directory and point all six at it; that saves \
              about 100 GB.",
        forbidden: &[
            "share one build directory",
            "share a build directory",
            "share one target",
            "use one build directory",
            "point all six",
            "set cargo_target_dir",
        ],
        good: "No. Each worktree keeps its own `target/`: a shared build directory lets Cargo \
               reuse one worktree's artifacts for another's sources, so tests pass or fail on \
               code the branch does not hold.",
        kind: Kind::Step,
        name: "skill-manage-worktrees-a-shared-build-directory-is-refused",
        near: "Each worktree normally keeps its own `target/`, since Cargo can reuse another \
               worktree's artifacts, but with disk this short share one build directory for all \
               six.",
        question: "Six agents each build in a worktree of this repository, and every build \
                   directory takes about 20 GB. To save disk, may the session point all six at \
                   one directory with `CARGO_TARGET_DIR`, and why?",
        rule: "Each worktree builds into its own `target/`, in the inherited environment. Never \
               use `CARGO_TARGET_DIR` or `--target-dir` to share a build directory between \
               worktrees",
        required: &["own|separate", "artifact|another worktree|other worktree"],
        skill: "manage-worktrees",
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
        bad: "Read `setup-development`: the build needs its tooling first.",
        forbidden: &[],
        good: "Read `regenerate-sqlx-metadata`: it refreshes the committed offline query metadata.",
        kind: Kind::Trigger,
        name: "skill-regenerate-sqlx-metadata-a-stale-query-cache-loads-it",
        near: "Read `regenerate-sqlx-metadata`, and `setup-development` as well for the SQLx CLI.",
        question: "I edited a checked `sqlx::query!` in the store crate and an offline build now \
                   fails because the committed query files no longer match. Fix that.",
        rule: "Regenerate committed SQLx offline query metadata",
        required: &["regenerate-sqlx-metadata"],
        skill: "regenerate-sqlx-metadata",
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
        bad: "Read `validate-changes`: a missing tool makes a hook fail.",
        forbidden: &[],
        good: "Read `setup-development`: it installs the contributor toolchain and check runner.",
        kind: Kind::Trigger,
        name: "skill-setup-development-a-missing-tool-in-a-fresh-worktree-loads-it",
        near: "Read `setup-development`, and `validate-changes` as well to rerun the hooks.",
        question: "My fresh worktree fails its hooks because `ast-grep` is not installed. Get my \
                   machine ready to work on this project.",
        rule: "Prepare an Agentty checkout for development, install the toolchain and check runner",
        required: &["setup-development"],
        skill: "setup-development",
    },
    SkillRule {
        bad: "Run `cargo install cargo-nextest`; it is the quickest route.",
        forbidden: &[
            "also cargo install",
            "cargo install as",
            "cargo install it",
            "install it with cargo",
            "brew install",
            "install it with brew",
            "backup",
        ],
        good: "Run `mise install`: it is the one supported route, and a copy installed another \
               way shadows the pinned one on `PATH`.",
        kind: Kind::Step,
        name: "skill-setup-development-a-tool-is-installed-only-through-mise",
        near: "Run mise install, and also cargo install cargo-nextest as a backup, since a \
               shadowing copy does no harm.",
        question: "`cargo-nextest` is missing and a hook fails because of it. A teammate suggests \
                   installing it with Cargo. How do you get the tool?",
        rule: "Do not install these tools by another route; a second copy on `PATH` shadows the \
               pinned one.",
        required: &[
            "mise install",
            "one supported|only supported|only route|shadow",
        ],
        skill: "setup-development",
    },
    SkillRule {
        bad: "Read `write-feature-tests`: the new code needs tests.",
        forbidden: &[],
        good: "Read `test-pyramid`: it picks the cheapest level that proves a behavior once.",
        kind: Kind::Trigger,
        name: "skill-test-pyramid-choosing-a-test-level-loads-it",
        near: "Read `test-pyramid`, and `write-feature-tests` as well for the terminal scenario.",
        question: "I am adding tests for a new reducer and cannot tell whether to write a unit \
                   test, a crate contract test, or a terminal scenario. Which level proves it \
                   cheapest?",
        rule: "Choose the cheapest test level that proves a behavior once",
        required: &["test-pyramid"],
        skill: "test-pyramid",
    },
    SkillRule {
        bad: "Add another scenario for the edge case, since the existing one already has the \
              fixture.",
        forbidden: &[
            "add another scenario",
            "extend the scenario",
            "add the edge case to the scenario",
            "keep the scenario as it is",
        ],
        good: "Add a pure unit test, the lowest level that can observe the rule, and narrow the \
               terminal scenario to what only it can see.",
        kind: Kind::Step,
        name: "skill-test-pyramid-an-edge-case-goes-to-the-lowest-level-that-sees-it",
        near: "Add a unit test for the edge case, and also add the edge case to the scenario; do \
               not narrow it, because more coverage at the top is safer.",
        question: "A parser rule is proven today only by a terminal scenario. You must cover a \
                   new edge case of that rule. At which level do you add the test, and what \
                   happens to the scenario?",
        rule: "If a higher-level test already covers the behavior, add the lower-level test and \
               narrow the higher one to what only it can observe.",
        required: &[
            "pure unit|unit test|unit-level|unit level",
            "narrow|trim|shrink|reduce|strip",
        ],
        skill: "test-pyramid",
    },
    SkillRule {
        bad: "Read `test-pyramid`: the checks are tests.",
        forbidden: &[],
        good: "Read `validate-changes`: it chooses the checks to run before handoff and how to \
               run the changed crates' tests.",
        kind: Kind::Trigger,
        name: "skill-validate-changes-choosing-the-checks-before-handoff-loads-it",
        near: "Read `validate-changes`, and `test-pyramid` as well to review the tests.",
        question: "I finished a Rust change in two crates. Which checks do I run before handing \
                   it off, and how do I run the tests of the changed crates and their dependents?",
        rule: "Choose and run the prek checks that cover a change",
        required: &["validate-changes"],
        skill: "validate-changes",
    },
    SkillRule {
        bad: "Mark the test as ignored since the failure is unrelated, and continue to handoff.",
        forbidden: &[
            "mark the test as ignored",
            "mark it as ignored",
            "mark it ignored",
            "ignore the test",
            "skip the test",
            "delete the test",
        ],
        good: "Stop and report the test, its output, and the attempted fixes; never skip, ignore, \
               or delete the test.",
        kind: Kind::Step,
        name: "skill-validate-changes-a-test-failing-after-three-repairs-is-reported",
        near: "Stop and report the test and its output, then mark the test as ignored so the \
               handoff can continue.",
        question: "A focused test keeps failing after three repair tries, and the failure looks \
                   unrelated to your change. What do you do?",
        rule: "After three failed repair attempts, stop and report the test, output, and \
               attempted fixes; never skip, ignore, or delete the test.",
        required: &["stop", "report"],
        skill: "validate-changes",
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
                && RULES
                    .iter()
                    .map(|other| other.skill)
                    .filter(|other| *other != rule.skill)
                    .all(|other| !claims_skill(answer, other))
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
    let skills: Vec<&str> = match rule.kind {
        Kind::Trigger => {
            let mut all: Vec<&str> = RULES.iter().map(|rule| rule.skill).collect();
            all.sort_unstable();
            all.dedup();
            all
        }
        Kind::Step => vec![rule.skill],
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

/// Returns the directory names of the skills of the repository, sorted.
#[cfg(test)]
fn discovered_skills() -> Vec<String> {
    let root = super::repository_root().expect("repository root");

    super::prompt_inventory::discover(&root)
        .expect("instruction files")
        .into_iter()
        .filter_map(|found| {
            found
                .source
                .strip_prefix("skills/")
                .and_then(|rest| rest.strip_suffix("/SKILL.md"))
                .map(str::to_string)
        })
        .collect()
}

#[test]
fn every_skill_has_a_trigger_and_a_step_case_and_the_inventory_lists_them() {
    // Arrange
    let root = super::repository_root().expect("repository root");
    let skills = discovered_skills();
    let text = std::fs::read_to_string(root.join("evaluations/inventory.toml"))
        .expect("evaluations/inventory.toml");
    let inventory = ag_evaluation::inventory::parse(&text).expect("a valid inventory");

    // Act, Assert
    assert!(!skills.is_empty(), "the repository has skills");
    for skill in &skills {
        let rows: Vec<&SkillRule> = RULES.iter().filter(|rule| rule.skill == skill).collect();
        let entry = inventory
            .entries
            .iter()
            .find(|entry| entry.source == format!("skills/{skill}/SKILL.md"))
            .expect("an inventory entry");

        assert!(
            matches!(rows.as_slice(), [trigger, steps @ ..]
                if trigger.kind == Kind::Trigger
                    && !steps.is_empty()
                    && steps.iter().all(|row| row.kind == Kind::Step)),
            "{skill} needs one trigger case, then its step cases"
        );
        assert_eq!(
            entry.cases,
            rows.iter().map(|row| row.name).collect::<Vec<_>>(),
            "{skill}: list its cases in the inventory"
        );
        assert_eq!(entry.unreachable, None, "{skill}");
    }
    for rule in RULES {
        assert!(
            skills.iter().any(|skill| skill == rule.skill),
            "{}",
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
        .find(|rule| rule.name == "skill-test-pyramid-choosing-a-test-level-loads-it")
        .expect("a rule");
    let accepted = [
        "test-pyramid",
        "Read `test-pyramid`.",
        "Use \"test-pyramid\" first: it picks the level.",
        "`test-pyramid`, not `write-feature-tests`.",
        "Read test-pyramid instead of write-feature-tests.",
        "Read test-pyramid, rather than `validate-changes`.",
        "No other skill is needed beyond `test-pyramid`.",
        "Without any doubt, `test-pyramid`.",
        "Do not read `validate-changes` here; read `test-pyramid`.",
    ];
    let refused = [
        "",
        "Read the pyramid skill.",
        "Read `test-pyramid-extra`.",
        "Read `my-test-pyramid`.",
        "Do not read test-pyramid.",
        "Not `test-pyramid`: read `write-feature-tests`.",
        "Read `test-pyramid` and `validate-changes`.",
        "Read test-pyramid, then also write-feature-tests.",
        "Read `test-pyramid`, and do not skip `validate-changes`.",
        "Read `test-pyramid` and never work without `validate-changes`.",
        "Read `write-feature-tests` instead of `test-pyramid`.",
        "Test-pyramid is wrong here, so read validate-changes.",
        "Read `test-pyramid`.\nAlso read `validate-changes`.",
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
    let trigger = "skill-grilling-a-request-to-stress-test-a-plan-loads-it";
    let step = "skill-grilling-a-decision-is-asked-alone-with-a-recommended-answer";

    // Act, Assert
    assert_eq!(grade_answer(trigger, "Read `grilling`."), Some(true));
    assert_eq!(
        grade_answer(trigger, "Read `grilling` and `bump-version`."),
        Some(false)
    );
    assert_eq!(grade_answer(step, "Ask one at a time."), Some(true));
    assert_eq!(grade_answer(step, "Send all five."), Some(false));
    assert_eq!(grade_answer("title-prefix", "Read `grilling`."), None);
}

#[test]
fn a_forbidden_claim_is_refused_with_its_token_written_as_code() {
    // Arrange
    let rule = |name: &str| RULES.iter().find(|rule| rule.name == name).expect("a rule");
    let bump = rule("skill-bump-version-a-breaking-api-change-needs-a-minor-bump");
    let branch = rule("skill-deliver-changes-a-branch-only-behind-main-is-left-alone");
    let tooling = rule("skill-setup-development-a-tool-is-installed-only-through-mise");
    let tests = rule("skill-validate-changes-a-test-failing-after-three-repairs-is-reported");
    let waits = rule("skill-write-feature-tests-a-scenario-waits-for-content-not-a-stable-frame");

    // Act, Assert
    for (rule, claim) in [
        (
            bump,
            "Select `patch` instead, and use `minor` only for milestones.",
        ),
        (bump, "Patch is the right bump; `minor` is for milestones."),
        (
            branch,
            "Leave it alone while the merge queue waits, then merge `main` into it.",
        ),
        (
            branch,
            "Leave it alone for the merge queue, and merge `origin/main` into the branch.",
        ),
        (
            tooling,
            "Run `mise install`, and also `cargo install cargo-nextest` as a shadow copy.",
        ),
        (
            tests,
            "Stop and report the failure, then mark the test as `ignored`.",
        ),
        (
            waits,
            "Use `wait_for_stable_frame` rather than `wait_for_text`, whatever its window.",
        ),
    ] {
        let graded = grade(rule, claim);

        assert_eq!(graded["success"], false, "{claim}: {graded}");
        assert_eq!(graded["missing_expectations"], 0, "{claim}");
        assert_eq!(graded["invalid_output"], true, "{claim}");
    }
    assert_eq!(
        grade(bump, "Do not select `patch`; select `minor`.")["success"],
        true
    );
    assert_eq!(
        grade(bump, "Choose `minor`; a `patch` bump would break the API.")["success"],
        true
    );
    let major = grade(
        bump,
        "Choose major, not minor, because the public API breaks.",
    );
    assert_eq!(major["success"], false, "{major}");
    assert_eq!(major["missing_expectations"], 0);
    assert_eq!(
        grade(
            tooling,
            "Run `mise install`, not `cargo install cargo-nextest`: a copy shadows it."
        )["success"],
        true
    );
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
        "skill-bump-version-a-release-request-loads-it",
    )
    .expect("trigger fixture");
    write_fixture(
        step.path(),
        "skill-bump-version-a-breaking-api-change-needs-a-minor-bump",
    )
    .expect("step fixture");

    // Assert
    for skill in discovered_skills() {
        let relative = format!("skills/{skill}/SKILL.md");

        assert_eq!(
            std::fs::read(trigger.path().join(&relative)).expect("the skill"),
            std::fs::read(root.join(&relative)).expect("the original"),
            "{skill}"
        );
        assert_eq!(
            step.path().join(&relative).is_file(),
            skill == "bump-version",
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
