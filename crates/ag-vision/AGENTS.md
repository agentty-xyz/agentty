# ag-vision

Agentty Vision's review core: one read-only review of a pull request by a model, from
the first message to the Markdown body a program posts. A program composes it with what
it owns: how it prepares the head commit's files, which identity it posts under, and the
model, limits, name, and notice it passes in.

## Boundaries

- Keep the crate free of hosting: no store, queue, quota, GitHub App identity, JWT, or
  check-run code, environment reading, or default model. The caller passes the model as
  an `ag-harness` client and its catalog entry, or as a `model::ModelChoice` with its
  key and base URL, the limits of each review, the name it reviews under, an optional
  data-use `report::Notice`, and GitHub's token and API URL.
- `github` is the crate's only network code: the pull request, its diff, its reviews,
  and posting one, behind the `github::PullRequestHost` port. Programs test against its
  fake, and its own tests answer from a local fake server, never from GitHub.
- `agent::ReviewAgent`, and `model`, whose `ModelChoice` builds one and which re-exports
  the shared base-URL check for programs, are the crate's only use of `ag-harness`: a
  read-only, one-shot review tool loop that starts no agent CLI, which the
  execution-boundary check allows.
- The tools only read. Every path a tool receives is untrusted model output and stays
  inside the tree, every result is bounded, and nothing from the repository runs: never
  add a tool that writes, runs a command, or reaches the network.
- Every string the model writes reaches the review body as one inert inline code span,
  through `render`. A finding's file must be a `render::plain_path`.
- `agent::Failure` lists the reasons a program records for a review that could not
  finish, and a program maps it exhaustively; add a variant only on purpose.
- Keep fixtures and cases synthetic: invented repositories, people, and pull requests.

## Instructions

- The prompt's template `templates/review.txt`, the scope sentences, the tool
  descriptions, and the output schema are instructions a model reads. Programs depend on
  their exact bytes, which the golden files in `tests/golden/` pin.
- `evaluations/inventory.toml` lists each with its cases, and
  `src/evaluation_test/inventory_test.rs` compares them. A change to one lands on the
  scripted cases in `src/evaluation_test/`, their graders, and a current inventory.
