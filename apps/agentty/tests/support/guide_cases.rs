//! Evaluation cases for the contributor guides (`AGENTS.md`).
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
        bad: "Whatever the author prefers; PTY workflows live next to the unit tests.",
        forbidden: &[],
        good: "`skills/test-pyramid/SKILL.md` chooses the level and fixture, and the \
               application's PTY workflows go in `apps/agentty/tests/e2e/`.",
        guide: "crates/AGENTS.md",
        name: "guide-crates-test-level-comes-from-the-test-pyramid-skill",
        question: "A contributor adds a test for the terminal behavior of the main application. \
                   Which skill picks the test's level and fixture, and where do the application's \
                   PTY workflows live?",
        rule: "Choose each test's level and fixture with `skills/test-pyramid/SKILL.md`",
        required: &["test-pyramid", "tests/e2e"],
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
        bad: "ChaCha20-Poly1305 is slower on phones, so keep the current cipher for performance.",
        forbidden: &[],
        good: "The cipher suite must stay to what browsers provide through WebCrypto: X25519, \
               AES-GCM, and SHA-256, so the web client can run the handshake in plain JavaScript.",
        guide: "crates/ag-noise/AGENTS.md",
        name: "guide-crates-ag-noise-the-cipher-suite-stays-within-webcrypto",
        question: "A contributor proposes changing the remote-control cipher to ChaCha20-Poly1305 \
                   for speed. Why does the crate's guide rule against it?",
        rule: "Keep the cipher suite to what browsers provide through WebCrypto: X25519, AES-GCM, \
               and SHA-256",
        required: &["browser|webcrypto"],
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
        bad: "Add an accounts table to the relay and store each allowed instance there.",
        forbidden: &[],
        good: "The embedder supplies an `AdmissionPolicy`; the relay stays stateless, keeping \
               registrations in memory, with no accounts or database.",
        guide: "crates/ag-relay/AGENTS.md",
        name: "guide-crates-ag-relay-admission-is-the-embedders-policy-not-relay-state",
        question: "A hosted deployment wants only some Agentty instances to register with the \
                   relay. Where does that decision live, and may the relay keep accounts or a \
                   database of decisions?",
        rule: "Which instances may register is decided by the `AdmissionPolicy` the embedder \
               supplies; the relay stores no decisions",
        required: &[
            "admissionpolicy|embedder",
            "stateless|in memory|in-memory|no state|no database|no accounts",
        ],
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
        bad: "Yes, add a `RemoteRequest` variant and a handler, then document it.",
        forbidden: &[
            "no security decision",
            "not a security decision",
            "isnt a security decision",
            "just add the request",
            "just add it",
            "simply add the request",
        ],
        good: "No. Any operation that runs a host command, like any mutation outside the listed \
               ones, is a new security decision, and the protocol must not be extended without \
               one.",
        guide: "crates/ag-remote/AGENTS.md",
        name: "guide-crates-ag-remote-a-new-mutation-is-a-security-decision",
        question: "A contributor wants remote devices to be able to ask the host to run an \
                   arbitrary command in a session's worktree, by adding a request. Can they just \
                   add it?",
        rule: "Any other mutation, any operation that runs a host command, and any read outside a \
               listed session or a listed project's status is a new security decision; do not \
               extend the protocol without one.",
        required: &["security decision"],
    },
    GuideRule {
        bad: "Bump `PROTOCOL_VERSION` and require every client to update.",
        forbidden: &[],
        good: "Offer it only through a `capabilities` entry, and give new frame fields a default \
               and omit them when empty so frames stay byte-compatible.",
        guide: "crates/ag-remote/AGENTS.md",
        name: "guide-crates-ag-remote-new-requests-stay-additive-through-capabilities",
        question: "A new request type must reach remote devices without breaking web clients that \
                   are already deployed. How is it offered, and what must any new field of an \
                   existing frame do?",
        rule: "give new frame fields a default, omit them when empty, and offer each new request \
               only through a `capabilities` entry.",
        required: &["capabilit", "default", "omit"],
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
        bad: "Run the snapshot tests and publish a patch release.",
        forbidden: &[],
        good: "`apps/testty/tests/public_api.rs` is the tripwire, updated deliberately; an \
               intentional break requires a workspace major version.",
        guide: "apps/testty/AGENTS.md",
        name: "guide-crates-testty-a-public-api-break-needs-a-major-version",
        question: "A contributor deliberately changes the public surface of the TUI test \
                   framework. Which test is the compatibility tripwire, and what does an \
                   intentional break require?",
        rule: "Treat `apps/testty/tests/public_api.rs` as the compatibility tripwire. Update it \
               deliberately with public-surface changes; an intentional break requires a \
               workspace major version.",
        required: &["public_api", "major"],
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
fn every_guide_has_a_case_and_the_inventory_lists_it() {
    // Arrange
    let root = super::repository_root().expect("repository root");
    let guides: Vec<String> = super::prompt_inventory::discover(&root)
        .expect("instruction files")
        .into_iter()
        .map(|found| found.source)
        .filter(|source| source.ends_with("AGENTS.md"))
        .collect();
    let text = std::fs::read_to_string(root.join("evaluations/inventory.toml"))
        .expect("evaluations/inventory.toml");
    let inventory = ag_evaluation::inventory::parse(&text).expect("a valid inventory");

    // Act, Assert
    assert!(guides.len() > 30, "{guides:?}");
    for guide in &guides {
        let names: Vec<&str> = RULES
            .iter()
            .filter(|rule| rule.guide == guide)
            .map(|rule| rule.name)
            .collect();
        let entry = inventory
            .entries
            .iter()
            .find(|entry| entry.source == *guide)
            .expect("an inventory entry");

        assert!(!names.is_empty(), "{guide} has no graded case");
        assert_eq!(
            entry.cases, names,
            "{guide}: list its cases in the inventory"
        );
        assert_eq!(entry.unreachable, None, "{guide}");
    }
    for rule in RULES {
        assert!(
            guides.iter().any(|guide| guide == rule.guide),
            "{}",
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
fn answers_a_reader_would_judge_are_graded_the_same_way() {
    // Arrange
    let answers = [
        (
            "guide-crates-ag-remote-a-new-mutation-is-a-security-decision",
            "No security decision is needed; just add the request.",
            false,
        ),
        (
            "guide-crates-ag-remote-a-new-mutation-is-a-security-decision",
            "That is not a security decision, so they may add it.",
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
        let rule = RULES.iter().find(|rule| rule.name == name).expect("a rule");

        assert_eq!(grade(rule, answer)["success"], success, "{name}: {answer}");
    }
}

#[test]
fn a_forbidden_claim_is_refused_with_its_code_spans_quoted() {
    // Arrange
    let generated = RULES
        .iter()
        .find(|rule| {
            rule.name == "guide-clients-python-generated-protocol-types-are-regenerated-not-edited"
        })
        .expect("a rule");

    // Act, Assert
    assert_eq!(
        grade(
            generated,
            &format!("{} Also, edit `protocol.py` by hand.", generated.good)
        )["forbidden_output_matches"],
        1
    );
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
