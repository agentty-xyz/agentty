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
   owning crate, not inline in Rust. A `.txt` template holds text the Markdown formatter
   must not rewrap, such as a one-line instruction; pin its exact rendering in a test.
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
   - `AGENTS.md` and `skills/`: durable contributor rules and focused workflows. Avoid
     duplicated inventories, forced findings, or unconditional documentation fetches
     when suitable current evidence is already available.
1. Verify contracts with unit and integration tests: schema selection, native
   instruction delivery, evidence round trips, bootstrap invalidation, permission
   boundaries, and preservation of user-owned content. Line coverage and prompt string
   assertions establish these contracts; they do not establish model quality.
1. Evaluate behavior. Cases in `apps/agentty/tests/prompt_evaluation_grader.rs` exercise
   the production Run Worker → Agent Runtime → Harness → LLM path, in committed Git
   fixtures. Deterministic fixtures test graders and transport boundaries; live cases
   run from `apps/agentty/tests/prompt_evaluation.rs`, are opt-in, and fail visibly on
   missing infrastructure. Run
   `prek run prompt-evaluation --all-files --hook-stage manual` with the explicit
   provider, model, reasoning level, and repetition count the live file documents. "Live
   Runs" below says when a change needs one.
1. Record prompt fingerprint, case fingerprint, provider/model/effort, case/repetition,
   success, unsupported claims, false findings, unnecessary questions, protocol repairs,
   tool activity, tokens, and latency. `crates/ag-evaluation` defines the record and
   fingerprints each case's task prompt with SHA-256. Unavailable telemetry must remain
   unknown rather than being reported as zero.
1. Compare a baseline and candidate on identical cases and settings with repeated runs.
   Keep artifacts and review failures before claiming an improvement. Include
   adversarial reports and diagnostics, resumed policy changes, unavailable research
   capabilities, status steering, objective replacement, review omissions in unchanged
   code, valid versus invalidated checks, and quoted/multiline utility output. Add
   task-specific examples only for decisions that evaluations expose.
1. Validate the rest of the change through `skills/validate-changes/SKILL.md`.

## Inventory

`evaluations/inventory.toml` lists every instruction a model reads, one
`[[instruction]]` per file, with `id`, `kind`, `source`, `owner`, `sha256` (the
`shasum -a 256` of the file), and `cases`, the names of the cases in
`prompt_evaluation_grader.rs` that evaluate it. The listed instructions are every file
in a `template` directory under `crates/*/src` or `apps/*/src`, each bundled agent, each
`AGENTS.md`, each `skills/*/SKILL.md`, and the recorded Harness built-in tool
definitions, which stand in for the descriptions that are Rust constants. The test
`every_instruction_is_listed_in_the_inventory_with_its_cases` fails on:

- an instruction without an entry, or an entry whose file is not an instruction;
- a `sha256` that no longer matches the file: review the instruction's cases, then paste
  the hash the failure prints;
- a case name that `cases()`, `bash_cases()`, and `harness_cases()` do not return;
- an entry with neither `cases` nor `unreachable`, or with both.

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
decision one of its steps settles, in `support/skill_cases.rs`. The test
`no_note_to_a_model_is_written_inline_in_rust_code` fails on a `[harness]` or
`[application instructions` note written in Rust code instead of a `template` file, so a
new note joins the inventory. Add a new instruction by creating its file, then its
entry.

## Live Runs

A change to an instruction that a live case covers needs a live run of those cases,
compared with a baseline, before it merges. A case covers the instructions of its task
prompt and the protocol and agent policy around it. The case fingerprint changes with
the task prompt only, so a change to the surrounding policy needs the run even when
every row reads `unchanged`.

1. Choose the baseline: the newest committed results file for the same provider, model,
   effort, and repetitions. When none exists, run the affected cases on the unchanged
   code first, writing the records to the results path below.
1. Run the cases the change affects, named in `AGENTTY_EVAL_CASES`, with
   `AGENTTY_EVAL_OUTPUT=<path>` set to the results path and
   `AGENTTY_EVAL_BASELINE=<path>` set to the baseline. The run prints the records on
   standard output and, on standard error, a Markdown table with each case's success
   rate, mean tokens, and mean latency before and after, and whether its fingerprint
   changed.
1. Commit the results as `evaluations/results/<date>-<provider>-<model>-<effort>.jsonl`,
   with `/` in the model name written as `-`. A passed repetition stores no response; a
   failed one keeps its response and error text, so review each before committing it and
   before claiming the change helps.
1. Put the table in the pull request description, and name the provider, model, effort,
   and repetitions of the run. Without credentials, report the live run as not run.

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
results. Report live evaluation as not run when credentials or network are unavailable;
passing deterministic checks is not a substitute.
