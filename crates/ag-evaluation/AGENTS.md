# ag-evaluation

Records, fingerprints, claim-aware phrase grading, baseline comparison, and the
instruction inventory check for prompt evaluations. Agentty's `prompt_evaluation`, the
`evaluation` test of `ag-harness`, and the `check-inventory` hook use it, and so can any
program that embeds `ag-harness` to evaluate its own prompts.

## Boundaries

- Keep the crate free of Agentty types and model calls, and of async runtimes except
  behind the off-by-default `scripted-model` feature. Callers run the cases and grade
  the answers; the crate only grades phrases, stores records, compares runs, and checks
  an inventory against instructions the caller discovered.
- Keep `scripted_model` test support only: a loopback server that answers a script and
  records requests, never a client of a real model. The execution boundary keeps
  `ag-harness` out of this crate's dependencies, so
  `crates/ag-harness/tests/scripted_model.rs` runs a harness agent over it; the crate's
  dev-dependency on itself keeps its own tests in every plain test run.
- Treat the stored record as a file format: results are committed under
  `evaluations/results/` and read back as a baseline. Add a field as optional and
  defaulted so older files still load, and never reuse or retype a field.
- Report telemetry a run cannot measure as `None`, never as zero.
- Keep phrase grading conservative and deterministic. A change to it moves the grade of
  every case; run the case graders in `apps/agentty/tests/prompt_evaluation/grader.rs`
  and `crates/ag-harness/tests/evaluation/`, which also holds the cases of the
  contributor guides and skills, and review which verdicts changed.

## Integration

- Consult `crates/ag-evaluation/src/lib.rs` for the record, fingerprint, and comparison
  contract, and `skills/evaluate-prompts/SKILL.md` for what a changed instruction lands
  on and how to run a live evaluation on a local model.
