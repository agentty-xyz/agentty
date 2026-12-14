# `ag-vision`

Agentty Vision's review core: one read-only review of a pull request by a model, from
the first message to the Markdown body a program posts.

- **Prompt.** `prompt::review_prompt` renders the instructions, the guide files at the
  top of the head commit (`AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md`), and the pull
  request's title, description, and diff, each fenced as untrusted data.
- **Tools.** `tool::ReviewTree` offers `list_directory`, `read_file`, and `search_text`
  over the head commit's files. They only read, refuse any path that leaves the tree,
  follows a symbolic link, or enters Git's metadata (`.git`, which may hold a token),
  and bound every result.
- **Agent.** `agent::ReviewAgent` runs the review on any `ag-harness` model under a cost
  cap, a limit of model turns, a context budget, and a wall-clock limit, and answers a
  typed review or an `agent::Failure`.
- **Model.** `model::ModelChoice` wraps `ag-harness`'s `provider/model` choice of any
  provider that takes an API key and builds the agent for it with the key and base URL
  the program passes; `model::checked_base_url` is the shared check for that base URL.
- **Body.** `render::review_body` turns the answer into a Markdown review in which every
  string the model wrote is one inert inline code span.
- **Reports.** `report` says what of the repository a review read, why it failed, and
  why a pull request gets none, under the name the program passes and with its optional
  data-use notice.
- **GitHub.** `github::GithubClient` reads the pull request and its diff and posts the
  review as `COMMENT` or `APPROVE` with a token, such as a GitHub Actions job's
  `GITHUB_TOKEN`, against `https://api.github.com` or a GitHub Enterprise Server API.
  Every posted body ends with a hidden marker of its head commit, by which the client
  finds an earlier review of that commit, so a rerun posts no second review. It does not
  retry: each failure says whether it is transient and how long a rate limit asks to
  wait, and a transient failure to post may still have posted the review.

The crate reads no configuration or environment, names no model provider, and keeps no
state: the program that embeds it passes GitHub's token and API URL, prepares the head
commit's files, and chooses the model and limits. It has no GitHub App identity or
check-run code. It has no crates.io release; depend on it from this repository.
