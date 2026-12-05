---
name: verify-forge-text
description: Re-run the live check of the forge text cleaners against GitHub in a private throwaway repository or GitLab in a private throwaway project, record what the forge did with each cleaned and raw text, and keep the fixtures that the fixture test reads current. Use after a cleaner, the corpus, or the text the host sends to a forge changes, when the fixture test reports stale observations, and before the first use of the cleaners on another forge.
---

# Verify Forge Text

A cleaner is only known to work when a real forge has been shown its output. This skill
sends every hostile input of a corpus through GitHub or GitLab twice, cleaned and raw as
the control, and records what the forge did. The raw control proves the input is
hostile; the cleaned text must do nothing. The sections below describe GitHub; "GitLab"
lists what differs there.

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
  cleaners leave on purpose (a link stays a link), `inert` lists the forges that ignore
  the case even raw, `forges` limits a case to the forges it can affect, `gaps` lists,
  by forge and channel, the effects a live run found that the cleaners do not stop yet
  (an entry is deleted once the cleaners stop the effect, and the test fails while one
  stays that the run no longer shows; none is listed at present), and `needle` is text
  that must stay visible.
- `crates/ag-session/tests/contract/forge_text/observed/github.json` and
  `observed/gitlab.json`: per case, its `input`, the cleaned text `sent` per channel,
  and the effects of each variant in each channel; for GitLab also the `versions` of
  `glab` and of GitLab and the yes-or-no `facts` that belong to no case.
- `crates/ag-session/tests/contract/forge_text_live.rs`: the fixture test. It fails on a
  case without an observation, a cleaned text with an effect that is not allowed, a raw
  control with none (or an inert one with one), an observation of another input or of
  text the cleaners no longer produce, and a corpus naming a mention, URL, or issue
  outside the stand-ins.
- `forge-text collect` (`crates/ag-xtask/src/forge_text/`) sends the cases and saves
  what the forge rendered and did; `forge-text classify` turns that into
  `observed/github.json` or `observed/gitlab.json`; `forge-text rich` is GitLab's one
  step by hand. `--forge github` is the default.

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

   A change that adds or alters only cases whose effects are read from rendered text
   (categories `definition`, `fence`, `html`, `image`, `link`, and `math`) needs no run
   of the whole corpus: send those cases with `collect --only`, then give `classify` the
   same ids with `--only`. It replaces just those cases in the existing observation file
   and keeps every other case, and the facts and versions that belong to no case;
   `checked` becomes the date of that run, so the rest was last seen on the date before
   it. It reads neither the target issues' timelines nor the workflow runs, so it
   refuses a case of any other category.

1. Run `mise exec -- cargo test -p ag-session --test contract forge_text_live`, then
   delete the repository and confirm it is gone.

## Recorded behavior of GitHub

Seen on 2026-12-04 with `gh` 2.105, `gh stack` 0.3, and Git 2.54.

- A link reference definition, `[x]: dest`, seen on 2026-12-05 with the same tool
  versions: it hid its line in a pull request body, which the body cleaner already
  escapes, and hid nothing in the squash commit or a pushed commit message, which GitHub
  does not render as Markdown; the cleaned cases showed nothing hidden and no link.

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

## GitLab

The same corpus goes through a private throwaway project under the owner's own account,
with `glab` and the same rules: get the owner's approval, create exactly one project
named for its purpose and date, touch nothing else on GitLab, and delete the project
when the live check is done. The stand-ins and the real names are swapped the same way.

### What differs

| Subject             | GitHub                                    | GitLab                                                          |
| ------------------- | ----------------------------------------- | --------------------------------------------------------------- |
| Request             | pull request                              | merge request; channels `mr_title`, `mr_body`                   |
| Squash and merge    | squash commit from the title and the body | squash for the title and description roles, a merge commit for  |
|                     |                                           | the commit role, both from the project's templates              |
| Skipped checks      | no workflow run for the commit            | a pipeline listed as `skipped`, or none, for the commit or for  |
|                     |                                           | the merge request                                               |
| Reference effect    | issue link or timeline entry              | an anchor of a kind that notifies or cross-references; a label, |
|                     |                                           | milestone, or snippet link is only a link                       |
| Quick action effect | none                                      | `quick_action`: a label, a closed state, a moved target, or a   |
|                     |                                           | retitled merge request that the description changed             |
| Diagram, math       | `mermaid`, `geojson`, math                | `mermaid` and other renderers, math, from `data-canonical-lang` |

Cases of the corpus with `forges: ["gitlab"]` (quick actions, closing forms, GitLab
reference forms, merge templates, draft and autosquash markers) run only here.

### Setup

1. Create the project and give it two issues, the label `control`, a branch `target`
   with the merge request `!1` for it (never merged), a branch `check-target`, and the
   merge method `merge` with these templates, so the commit text of a merge shows:

   ```sh
   glab repo create <name> --private
   glab api -X PUT projects/<owner>%2F<name> -f merge_method=merge \
     -f squash_commit_template=$'%{title}\n\n%{description}' \
     -f merge_commit_template=$'%{title}\n\n%{description}\n\n%{all_commits}'
   ```

1. Push this pipeline file to `main`. Branches named `s-*` and changes under
   `skipcases/` start a pipeline, which is how a skip marker is read; no runner choice
   matters, since a pipeline's existence and status are read:

   ```yaml
   workflow:
     rules:
       - if: $CI_PIPELINE_SOURCE == "merge_request_event" && $CI_MERGE_REQUEST_SOURCE_BRANCH_NAME =~ /^s-/
       - if: $CI_COMMIT_BRANCH =~ /^s-/ && $CI_OPEN_MERGE_REQUESTS == null
       - if: $CI_COMMIT_BRANCH == $CI_DEFAULT_BRANCH
         changes: ['skipcases/**/*']

   ping:
     script: ["echo ok"]
   ```

1. Write the cleaned corpora and make one clone per process as for GitHub, with
   `git@gitlab.com:<owner>/<name>.git` as `origin`.

### Run

- `forge-text collect --forge gitlab --dir <dir> --repo <owner>/<name> --slot <slot> [--only ...] [--variants ...] [--suffix=<suffix>]`
  sends each case in three merge requests per variant (title, description, commit),
  reads each before its merge as GitLab rendered it, merges it, reopens the target
  issues first, and reads the commits of the merge. It sends only to this project's own
  merge requests, never a merge, approval, assignment, review request, or mention quick
  action. GitLab answers bursts with HTTP 429, which the command waits out; about 7
  processes keep up. A merge request merged by an earlier run that stopped before saving
  is read, not merged again; if a resume fails because a merge request already exists
  for a branch, close that merge request, delete its branch, and drop the unfinished
  record from the state file.
- `forge-text rich --dir <dir> --repo <owner>/<name> --slot <slot>` opens the one merge
  request whose description a person edits in GitLab's rich text editor. It stops and
  names the steps: open the merge request, choose Edit, switch the description to the
  rich text editor, type one letter at the end of its first line, save; run it again to
  read the result. A run whose state lacks the edit, because the run directory was lost,
  adopts the merge request already open on the branch instead of opening one: it reads
  the edit from what GitLab holds now, and only when the first line of the description
  is the posted line with exactly one letter added.
- `forge-text classify --forge gitlab --dir <dir> --repo <owner>/<name> --date <date> --slots <slot>,... [--only <id>,...]`
  writes `observed/gitlab.json`. It refuses before writing when a merge request is
  unfinished, was sent other text than the stand-in file holds, has no pipeline for a
  commit it must have one for (a pipeline listed as `skipped` counts), or when the edit
  has not been read; with `--only` it needs no edit and keeps the earlier facts and
  versions.

### Recorded behavior of GitLab

Seen on 2026-12-04 with GitLab 19.7.0-pre, `glab` 1.133.0, and Git 2.54.

- A person's edit of a cleaned description in the rich text editor (one letter added to
  its first line, then saved) kept every escaped line-leading `/` and ran no quick
  action: no label, title, state, or target branch changed. Recorded as
  `rich_edit_escapes_kept` and `rich_edit_quick_action` in `observed/gitlab.json`.
- A raw text is inert on GitLab, as the corpus records with `inert`, for: a name behind
  a hidden character, `GH-12`, `/issues/12`, `/pull/12`, `/discussions/12` and relative
  or protocol-relative links to an issue (GitLab links none of them without its host),
  `[no ci]`, `[skip actions]`, `[actions skip]`, a `skip-checks:` trailer, a `WIP:`
  title, `Fixup!` (only lowercase `fixup!` and `squash!` mark a draft), `%{...}` merge
  template placeholders in a title or description, and GeoJSON. A quick action is run
  only from the start of a line outside a list, a block quote, a table, and a fence;
  indented text, a lazy continuation, a line separator, and a no-break space before it
  stop it.
- Found in cleaned text: `GL-12` after a letter, `[issue:12]` and `[work_item:12]` (the
  first closes an issue after a closing keyword), and `/issues/incident/12` linked an
  issue; the cleaners now break them. GitLab also renders a squash or merge commit's
  message as Markdown: a title or a commit message kept as written showed an image, an
  HTML element, or math in a merge commit's description. The cleaners now break that
  markup in titles and commit messages, and both forges were seen again with it.
- A link reference definition, `[x]: dest`, seen on 2026-12-05 with the same tool and
  GitLab versions, checked by hand since a partial run does not rewrite them: a
  description, the squash commit, and the merge commit rendered nothing for a line that
  was one, even a subject, and linked a later `[x]` to `dest`. A title and a commit
  message now break every `]:` as `] :`, and the cleaned cases showed no hidden text and
  no link on GitLab. GitHub hid the line only in a pull request body, which already
  escapes it, and rendered no commit message or squash commit as Markdown.
- A skipped pipeline is listed, with status `skipped` and source `push` or
  `merge_request_event`, for `[skip ci]` and `[ci skip]` in any case, on the first or a
  later line of a commit message or in a merge request title, and for the push option
  `-o ci.skip`; it is the sign of a skipped check, so a listed pipeline counts only when
  its status is not `skipped`.
- `glab mr create --draft` titles the merge request `Draft: <title>` (`draft: true`);
  `glab mr update <n> --ready` and `--draft` remove and add the prefix and each prints
  `- Updating merge request !<n>`, `✓ marked as ready` or `✓ marked as Draft`, and the
  URL, whether or not the state changes.
- A merge request closed with `glab mr close` prints `✓ Closed merge request !<n>.`; a
  second one for its branch opens. While one is open, a third fails with exit 1 and
  `POST .../merge_requests: 409 {message: [Another open merge request already exists for this source branch: !<n>]}`,
  after `Created recovery file: <path>`.
- A stack: merging the first merge request with `--remove-source-branch` (the API's
  `should_remove_source_branch`) retargets the second to the default branch; merging it
  without removal leaves the second aimed at the merged branch until
  `glab mr update <n> --target-branch main` prints `✓ set target branch to "main"`.
- `glab mr merge <n> --yes` prints `! No pipeline has been run on <branch>` and
  `✓ Merged!`, and may answer
  `All attempts fail: #1: PUT .../merge_requests/<n>/merge: 405 {message: 405 Method Not Allowed}`
  while GitLab has not settled whether the merge request can merge
  (`detailed_merge_status` flips between `unchecked` and `mergeable`); the same request
  through `glab api -X PUT` then merges, which `collect` uses.
- A pipeline with an optional manual job ends `success` while the job reads `manual` and
  `glab ci status` lists it as `(manual) • not started`. `glab ci cancel pipeline <id>`
  prints `✓ Pipeline #<id> is canceled successfully.` with exit 0 even for a finished
  pipeline, which stays `success`; a running one reads `canceling`, then `canceled`.
- `glab` prints `glab: HTTP 429` and
  `glab: rate limited by burst_traffic_per_user_free_plan, retry after 38s` when
  requests come too fast.
- A refused lease, with the same `git push` as above, exits 1 with
  `[rejected] (stale info)`, also when the lease expects no branch and one exists; a
  branch that already holds the commit prints `[up to date]` and exits 0; a push that
  creates a branch also prints `remote: To create a merge request for <branch>, visit:`
  and a link.
