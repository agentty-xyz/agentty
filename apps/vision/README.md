# Agentty Vision (`agentty-vision`)

Agentty Vision reviews a pull request with a model and posts one review. This package
builds the `agentty-vision` binary, which composes the
[`ag-vision`](../../crates/ag-vision/README.md) review core for a GitHub Actions job:
`agentty-vision review` reviews one pull request and exits.

The review only reads: the model gets the pull request's title, description, and diff,
the guide files of the head commit, and read-only tools over the checked-out head. It
never runs the repository's code. The review says what the pull request changes and what
it may break, as a comment by default.

## Install and run

Agentty Vision has no release yet.
[Add Vision to a Repository](https://agentty.xyz/docs/vision/setup/) installs it from
source, adds it to a repository through the
[Agentty Vision action](../../actions/vision/README.md), and tries a review locally.
[Configuration](https://agentty.xyz/docs/vision/configuration/) lists every setting, its
flag, its environment variable, and its default; `agentty-vision review --help` prints
the same reference.
[Pull Requests That Get No Review](https://agentty.xyz/docs/vision/setup/#vision-setup-skips)
and [Read the Check](https://agentty.xyz/docs/vision/setup/#vision-setup-check) say what
a run posts, skips, and exits with.
