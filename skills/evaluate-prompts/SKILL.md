---
name: evaluate-prompts
description: Change Agentty prompt templates, bundled agent definitions, or contributor instructions in the right owner, verify their contracts with tests, and compare baseline and candidate behavior with repeated prompt evaluations.
---

# Evaluate Prompts

Use this skill when a change edits a prompt template, a response contract, a bundled
agent definition, or durable contributor instructions. Root `AGENTS.md` defines the
required gates and the model execution boundary.

## Principles

Keep policy, task instructions, user steering, and evidence distinct. JSON-encode or use
collision-safe fences for tool output, history, and model-authored reports. Prefer
native additive developer/system instructions when supported; preserve provider coding
defaults and enforce permissions in the runtime. Agent definitions provide task behavior
within the user's scope; they cannot expand permissions or override application policy.

## Steps

1. Route the change to its owner. Instruction text lives in a template file of its
   owning crate, not inline in Rust, except the tool descriptions and run-time texts
   listed below. A `.txt` template holds text the Markdown formatter must not rewrap,
   such as a one-line instruction; pin its exact rendering in a test.
   - `crates/ag-protocol/src/template/`: common policy and response contracts. Schemas
     and examples must match each request profile; avoid copying schemas into
     application tasks.
   - `crates/ag-agent/src/agent/template/`: replay and presentation. Bootstrap
     fingerprints must cover durable policy; test legacy state, changed contracts, and
     lost context.
   - `apps/agentty/src/app/template/`: utility and workflow tasks. Request only fields
     the consumer needs, and distinguish requested work from observed changes and
     checks.
   - `crates/ag-session/src/template/`: review application instructions.
   - `crates/ag-session/src/agents/`: bundled agent definitions, parsed like repository
     agents.
   - `crates/ag-harness/src/template/` and `crates/ag-router/src/template/`: the
     feedback, summary, and instruction-file text the Harness sends, and the
     structured-output instructions the router sends. Each file holds one text; the
     file's final newline is not part of it, except where the text itself ends in one.
   - `crates/ag-harness/src/tool.rs` and `crates/ag-harness/src/builtin_tool.rs`:
     built-in tool descriptions and the notes in their results.
   - `crates/ag-sync` (MCP and planner) and `crates/ag-vision`: the texts their Rust
     code builds or renders at run time, which `crates/ag-sync/AGENTS.md` and
     `crates/ag-vision/AGENTS.md` name.
   - `AGENTS.md` and `skills/`: durable contributor rules and focused workflows. Avoid
     duplicated inventories, forced findings, or unconditional documentation fetches
     when suitable current evidence is already available.
1. Verify contracts with unit and integration tests: schema selection, native
   instruction delivery, evidence round trips, bootstrap invalidation, permission
   boundaries, and preservation of user-owned content. Line coverage and prompt string
   assertions establish these contracts; they do not establish model quality.
1. Evaluate behavior. Cases in `apps/agentty/tests/prompt_evaluation_grader.rs` exercise
   the production Run Worker → Agent Runtime → Harness → LLM path, in committed Git
   fixtures. Deterministic fixtures test graders and transport boundaries; they are the
   scripted cases a change lands on. Live cases run from
   `apps/agentty/tests/prompt_evaluation.rs`, are opt-in, and fail visibly on missing
   infrastructure. "Live Runs" below says how to run one against a local model.
1. Record prompt fingerprint, case fingerprint, provider/model/effort, case/repetition,
   success, unsupported claims, false findings, unnecessary questions, protocol repairs,
   tool activity, tokens, and latency. `crates/ag-evaluation` defines the record and
   fingerprints each case's task prompt with SHA-256. Unavailable telemetry must remain
   unknown rather than being reported as zero.
1. When you run live cases, compare a baseline and candidate on identical cases and
   settings with repeated runs. Keep artifacts and review failures before claiming an
   improvement. Include adversarial reports and diagnostics, resumed policy changes,
   unavailable research capabilities, status steering, objective replacement, review
   omissions in unchanged code, valid versus invalidated checks, and quoted/multiline
   utility output. Add task-specific examples only for decisions that evaluations
   expose.
1. Validate the rest of the change through `skills/validate-changes/SKILL.md`.

## Inventory

`evaluations/inventory.toml` lists every instruction a model reads, one
`[[instruction]]` per file, or per text that Rust builds, with
`source = "<file>#<name>"`. Each has `id`, `kind`, `source`, `owner`, `sha256`, and
`cases`, the names of the cases that evaluate it. The listed instructions are every file
in a `template` directory under `crates/*/src` or `apps/*/src`, each bundled agent, each
`AGENTS.md`, each `skills/*/SKILL.md`, the recorded Harness built-in tool definitions,
which stand in for the descriptions that are Rust constants, and the texts of
`crates/ag-sync` and `crates/ag-vision` that step 1 names.

An `inventory_test.rs` of the crate that builds the text checks the entries whose
`source` is one of its Rust files: it runs the code and knows that crate's cases. The
test `every_instruction_is_listed_in_the_inventory_with_its_cases` in
`prompt_evaluation_grader.rs` checks every other entry, against the cases that
`cases()`, `bash_cases()`, and `harness_cases()` return. Each fails on:

- an instruction without an entry, or an entry whose source is not an instruction;
- a `sha256` that no longer matches: review the instruction's cases, then paste the hash
  the failure prints. Run the formatter on a file first: its hash is the `shasum -a 256`
  of the formatted file. A `#name` entry's hash is of the text its test compares, so
  take it from the failure;
- a case name that its test does not know;
- an entry with neither `cases` nor `unreachable`, or with both.

Rerun the inventory tests after every rebase: a change on `main` to the same instruction
changes its hash.

`harness_cases()` in `apps/agentty/tests/support/harness_cases.rs` holds the cases only
Harness runs send: the notes the Harness answers a bad response with, startup and folder
guides, the `read` and `write` descriptions, the native system prompt, compaction, and
the router's output instructions. Each runs as a turn of a new Harness session in a
repository of its own. A live model seldom causes what most of them name, so each asks
for a task whose answer shows the model followed the instruction, and
`harness_cases_test.rs` proves the rest with a scripted provider: the next request
carries the note, a recovering answer passes the grader, and one that ignores it fails.

Every instruction gets cases when it joins the inventory. An entry has
`unreachable = "<reason>"` instead only for a text that no Agentty request can send,
such as one that only an embedder of the public Harness API reaches, so no case can run
it. A skill gets a trigger case, a request that should load it, and a step case, a
decision one of its steps settles, in `support/skill_cases.rs`. A new `AGENTS.md` gets
its entry and a case in `apps/agentty/tests/support/guide_cases.rs`. A guide or skill
case quotes the text it rests on, so rewording that text means updating the case. The
test `no_note_to_a_model_is_written_inline_in_rust_code` fails on a `[harness]` or
`[application instructions` note written in Rust code instead of a `template` file, so a
new note joins the inventory. Add a new instruction by creating its file, then its
entry.

## Live Runs

A changed instruction lands on its scripted cases: the deterministic tests and graders,
and the matching entry of `evaluations/inventory.toml`. No change needs a live run, and
none calls an external model API. A live run is optional and local: it runs against a
model on your own machine through an OpenAI-compatible endpoint, such as Ollama, and
needs no key. It checks the behavior of a prompt on that model, not on the models
Agentty serves, so treat a result as a regression signal.

1. Serve a model locally, for example `ollama serve` with `ollama pull qwen3:latest`.
   Set `OPENAI_COMPATIBLE_BASE_URL` when the endpoint is not Ollama's default
   `http://127.0.0.1:11434/v1`. For the Agentty cases, also set
   `OPENAI_COMPATIBLE_CONTEXT_WINDOW` to the window the server runs the model with, and
   expect a slow model to hit their 150-second limit per case.
1. Run the cases the change affects, named in `AGENTTY_EVAL_CASES`, with
   `AGENTTY_EVAL_OUTPUT=<path>` set to a scratch path. For the Agentty guide, skill, and
   prompt cases, run `prek run prompt-evaluation --all-files --hook-stage manual` with
   `AGENTTY_EVAL_PROVIDER=harness`, `AGENTTY_EVAL_MODEL=openai-compatible/qwen3:latest`,
   `AGENTTY_EVAL_EFFORT`, and `AGENTTY_EVAL_REPETITIONS`. For Sync's instruction and
   planner cases, use `AGENTTY_EVAL_PROVIDER=openai-compatible` and
   `AGENTTY_EVAL_MODEL=qwen3:latest`, as `crates/ag-sync/src/live_test_support_test.rs`
   documents. Neither needs a key.
1. To compare with an earlier run on the same model, set `AGENTTY_EVAL_BASELINE=<path>`.
   The run prints a Markdown table of each case's success rate, mean tokens, and mean
   latency before and after, and whether its fingerprint changed. Review each failed
   repetition's response before claiming the change helps.
1. Commit nothing from a local run unless you want it kept as history; the records
   already under `evaluations/results/` stay as the baselines they are. Name a local
   run's model and endpoint in the pull request description when you cite it.

## Sources

The
[Anthropic prompting guide](https://platform.claude.com/docs/en/build-with-claude/prompt-engineering/claude-prompting-best-practices)
and
[OpenAI prompting guide](https://developers.openai.com/api/docs/guides/prompt-engineering)
recommend explicit task contracts, clear context boundaries, representative examples,
and evaluations. Recheck provider capabilities when changing native transport fields;
these guides are design guidance, not evidence that a local prompt improves behavior.

## Handoff

Report the owners changed, the contract tests run, and the evaluation settings and
results. A change lands on its passing scripted cases; report a local live run only when
you made one, naming its model.
