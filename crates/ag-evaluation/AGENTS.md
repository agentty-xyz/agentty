# ag-evaluation

Records, fingerprints, claim-aware phrase grading, baseline comparison, and the
instruction inventory check for live prompt evaluations. Agentty's `prompt_evaluation`
uses it, and so can any program that embeds `ag-harness` to evaluate its own prompts.

## Boundaries

- Keep the crate free of Agentty types, model calls, and async runtimes. Callers run the
  cases and grade the answers; the crate only grades phrases, stores records, compares
  runs, and checks an inventory against instructions the caller discovered.
- Treat the stored record as a file format: results are committed under
  `evaluations/results/` and read back as a baseline. Add a field as optional and
  defaulted so older files still load, and never reuse or retype a field.
- Report telemetry a run cannot measure as `None`, never as zero.
- Keep phrase grading conservative and deterministic. A change to it moves the grade of
  every case; run the case graders in `crates/agentty/tests/prompt_evaluation_grader.rs`
  and review which verdicts changed.

## Integration

- Consult `crates/ag-evaluation/src/lib.rs` for the record, fingerprint, and comparison
  contract, and `skills/evaluate-prompts/SKILL.md` for when a live run is required and
  where results go.
