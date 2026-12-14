# Forge Answers No Code Reads

Answers of `gh` and `glab` seen during the live checks that no code reads or works
around. `skills/verify-forge-text/SKILL.md`, "Record", says where every other
observation lives.

## GitHub

Seen on 2026-12-03 with `gh` 2.105.

- `gh pr create` prints `hint:` lines about `gh event listen` on stderr.

## GitLab

Seen on 2026-12-04 with GitLab 19.7.0-pre and `glab` 1.133.0.

- `glab mr close` prints `✓ Closed merge request !<n>.`.
- GitLab opens a merge request for a branch whose earlier one was closed and refuses one
  while another is open: `glab mr create` exits 1 with
  `POST .../merge_requests: 409 {message: [Another open merge request already exists for this source branch: !<n>]}`,
  after `Created recovery file: <path>`.
- `glab ci status` lists an optional manual job as `(manual) • not started`.
- `glab ci cancel pipeline <id>` prints `✓ Pipeline #<id> is canceled successfully.`
  with exit 0, even for a finished pipeline.
