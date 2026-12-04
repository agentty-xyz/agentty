---
name: verify-forge-text
description: Re-run the live check of the forge text cleaners against GitHub in a private throwaway repository, record what the forge did with each cleaned and raw text, and keep the fixtures that the fixture test reads current. Use after a cleaner, the corpus, or the text the host sends to a forge changes, when the fixture test reports stale observations, and before the first use of the cleaners on another forge.
---

# Verify Forge Text

A cleaner is only known to work when a real forge has been shown its output. This skill
sends every hostile input of a corpus through GitHub twice, cleaned and raw as the
control, and records what GitHub did. The raw control proves the input is hostile; the
cleaned text must do nothing.

## Rules

- Get the repository owner's approval before creating anything on GitHub, and create
  exactly one private throwaway repository under the owner's own account, named for its
  purpose and date, such as `agentty-forge-text-check-<date>`. Delete it when done and
  confirm `gh api repos/<owner>/<name>` answers 404. Do nothing else on GitHub; never
  touch a repository of an organization.
- A mention may name only the repository's owner or a name for which
  `gh api users/<name>` answers 404; never a team or organization that exists. An issue
  reference or closing keyword may point only into the throwaway repository. A link or
  image may point only at `example.com` or the throwaway repository.
- The tracked fixtures hold stand-in names, never the owner's login, the repository's
  name, or a token. The stand-ins hold two hyphens in a row, which no GitHub login or
  organization can, so they name nobody. The command replaces them with the real names
  when it sends the corpus.
- Run `mise exec -- cargo run -q -p ag-xtask -- forge-text` from the repository root.
  Its files (the cleaned corpora, one clone and one state file per process) live in one
  run directory outside the checkout, named by `--dir`. The command checks that names
  stay plain and files stay inside that directory, and hands every argument to `gh` and
  `git` as its own entry, never through a shell.

## Files

- `crates/ag-session/tests/contract/forge_text/corpus.json`: the stand-in names and the
  cases, each with an `id`, a `category`, and the `text`. `allowed` lists effects the
  cleaners leave on purpose (a link stays a link), `control: "inert"` marks a case the
  forge ignores even raw, and `needle` is text that must stay visible.
- `crates/ag-session/tests/contract/forge_text/observed/github.json`: per case, its
  `input`, the cleaned text `sent` per channel, and the effects of each variant in each
  channel.
- `crates/ag-session/tests/contract/forge_text_live.rs`: the fixture test. It fails on a
  case without an observation, a cleaned text with an effect that is not allowed, a raw
  control with none (or an inert one with one), an observation of another input or of
  text the cleaners no longer produce, and a corpus naming a mention, URL, or issue
  outside the stand-ins.
- `forge-text collect` (`crates/ag-xtask/src/forge_text/`) sends the cases and saves
  what GitHub rendered and did; `forge-text classify` turns that into
  `observed/github.json`.

## Effects

Each is read from what GitHub rendered or recorded, not from the text:

| Effect            | Read from                                                       |
| ----------------- | --------------------------------------------------------------- |
| `mention`         | a user or team mention link in the rendered text                |
| `issue_reference` | an issue link in the rendered text, a cross-reference or commit |
|                   | reference on a target issue's timeline                          |
| `closes_issue`    | a recognized closing keyword, a pull request's closing          |
|                   | references, or a `closed` event on a target issue               |
| `checks_skipped`  | a pushed or merged commit that no workflow run belongs to       |
| `link`, `image`   | an anchor, an image                                             |
| `html_element`    | a tag GitHub's Markdown never writes, such as `details`         |
| `hidden_text`     | the case's `needle` missing from the rendered text              |
| `diagram`, `math` | a rendered diagram or map, rendered math                        |
| `draft`           | a pull request marked a draft                                   |

Channels are `pr_title`, `pr_body`, `squash_subject` and `squash_message` (the squash
commit made of the title and of the body), and `commit_message` (a pushed commit, which
a rebase merge then lands unchanged). Notifications themselves are not observable, so a
rendered mention or a timeline entry stands in for one.

## Run

1. Write the cleaned corpus twice, once with the stand-ins and once with the real names,
   and check that they differ only by those names:

   ```sh
   FORGE_TEXT_CLEANED_OUT=<dir>/cleaned.json mise exec -- cargo test -p ag-session \
     --test contract write_cleaned_corpus -- --ignored
   FORGE_TEXT_OWNER=<owner> FORGE_TEXT_REPO=<name> \
     FORGE_TEXT_CLEANED_OUT=<dir>/cleaned-real.json mise exec -- cargo test \
     -p ag-session --test contract write_cleaned_corpus -- --ignored
   ```

1. Create the private repository, with the workflow below, two issues to refer to, and
   squash commits made of the pull request title and body:

   ```yaml
   name: check
   on:
     push:
       paths: ['skipcases/**']
   jobs:
     ping:
       runs-on: ubuntu-latest
       steps:
         - run: echo ok
   ```

   ```sh
   gh repo create <owner>/<name> --private
   gh api -X PATCH repos/<owner>/<name> \
     -f squash_merge_commit_title=PR_TITLE -f squash_merge_commit_message=PR_BODY
   gh api repos/<owner>/<name>/issues -f title="Target one" -f body="Target."
   gh api repos/<owner>/<name>/issues -f title="Target two" -f body="Target."
   ```

   Push the workflow and a `README` to `main` before the first case, from a clone whose
   `origin` is the repository. Make one such clone per process, named `clone-<slot>` in
   the run directory. `collect` refuses a clone that is not a repository of its own or
   whose `origin` is not the repository.

1. Send the cases, as one process per slot with disjoint `--only` lists to run several
   at once. A process uses `<dir>/clone-<slot>` and `<dir>/state-<slot>.json`, and sends
   the real names from `<dir>/cleaned-real.json`. About 3 pull requests a minute per
   process. It resumes after an error, which a rate limit or a push the forge refuses
   for no reason can cause. A process that finishes also reads the target issues'
   timelines and the workflow runs.

   ```sh
   mise exec -- cargo run -q -p ag-xtask -- forge-text collect --dir <dir> \
     --repo <owner>/<name> --slot <slot> [--only <id>,<id>] [--variants cleaned,control] \
     [--suffix=<suffix>]
   ```

1. Write the observations:

   ```sh
   mise exec -- cargo run -q -p ag-xtask -- forge-text classify --dir <dir> \
     --repo <owner>/<name> --date <date> --slots <slot>,<slot>
   ```

   It reads the stand-in corpus `<dir>/cleaned.json` and writes `observed/github.json`.
   It exits before writing anything when a pull request is missing, unfinished, or was
   sent text other than the stand-in file holds, when the workflow did not run for a
   commit it must run for, when a target issue was closed as a closing case merged, or
   when an event on a target issue belongs to no pull request. Read a cleaned effect
   that is not allowed as a bug in a cleaner, not as noise: fix it, produce the cleaned
   corpus again, and send the cases whose text changed with `--suffix` set so their
   branches are new; the states of the replaced pull requests stay in `--slots`, which
   accounts for their events. List the slots in order: a case of a later slot replaces
   the same case of an earlier one.

1. Run `mise exec -- cargo test -p ag-session --test contract forge_text_live`, then
   delete the repository and confirm it is gone.

## Recorded behavior of GitHub

Seen on 2026-12-03 with `gh` 2.105, `gh stack` 0.3, and Git 2.54.

- Rendering: a mention in a pull request title is plain text, but the squash commit made
  of it links it; `&#64;name` is a mention in a body and not in a commit message; a name
  behind a zero-width character and a `WIP:` or `fixup!` title do nothing. A team
  mention was not sent: a user's repository has no team to name, so it is still to
  verify. `skip-checks:` skipped the checks only with two blank lines before it, which
  the cleaners collapse, so no cleaned case shows the break on its own. `/issues/12`,
  `/pull/12`, and `/discussions/12` link to the issue with no host before them, and
  `host/owner/repo/issues/12` links even without its scheme.

- `gh stack link` writes its answer to stderr and nothing to stdout, and exits 0:

  - `Created stack with 2 PRs (stack #54 (https://github.com/<owner>/<repo>/stack/54))`
  - `Updated stack to 4 PRs (stack #54 (https://github.com/<owner>/<repo>/stack/54))`
  - `Stack with 4 PRs is already up to date`, with no stack number, when the same pull
    requests are linked again by URL.
  - Given a stack number first, `Added 1 PR to stack #54 (...)` and
    `Stack #54 (...) is already up to date`.
  - Pull request and stack numbers share one sequence. A stack number that names no
    stack is read as a pull request:
    `failed to look up PR #1: ... Could not resolve to a PullRequest with the number of 1`,
    exit 4. One argument: `requires at least 2 arg(s), only received 1`, exit 1.
  - `gh pr create` prints `hint:` lines about `gh event listen` on stderr.

- `gh auth status` calls the API: one `GET https://api.github.com/` per account, as
  `GH_DEBUG=api gh auth status` shows. It needs the network.

- A refused lease,
  `git -c push.pushOption= push --porcelain --no-recurse-submodules --no-follow-tags --no-signed --force-with-lease=refs/heads/<branch>:<expected> -- <url> <commit>:refs/heads/<branch>`
  with `LC_ALL=C`, exits 1 when the branch is not where the lease expected it, and also
  when the lease expects no branch and one exists. Standard error is
  `error: failed to push some refs to '<url>'`; standard output is

  ```text
  To <url>
  !	<commit>:refs/heads/<branch>	[rejected] (stale info)
  Done
  ```

  A branch that already holds the commit prints
  `=	<commit>:refs/heads/<branch>	[up to date]` and exits 0 whatever the lease expected,
  and a push the lease allows prints ` 	<commit>:refs/heads/<branch>	<old>..<new>` (`*`
  and `[new branch]` for a new one). A new branch's push also prints `remote:` lines
  offering a pull request.
