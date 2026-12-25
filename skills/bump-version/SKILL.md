---
name: bump-version
description: Guide for bumping project versions, refreshing versioned site images, and running base release-preparation validations.
---

# Bump Version Workflow

Use this skill when preparing a version bump for the project. The repository's current
release flow is defined in `AGENTS.md`; this skill only covers choosing the bump,
updating version files, refreshing site images that show the version, running the
baseline validations that make the version-bump change ready for normal review, and the
approvals the release waits for once its tag exists.

## Workflow

1. **Version Selection**

   - Use the version or bump already specified by the user, including an accepted
     decision from earlier in the session. Otherwise select a bump using the release
     pattern below. Ask only when the release intent cannot be inferred from the change
     and session context.
   - Use the current repository release pattern when advising:
     - Prefer `patch` by default for fixes, small UX improvements, refactors, docs
       updates, model/config changes, and other incremental work within the current
       `0.y` line.
     - Use `minor` for milestone cuts: new top-level workflows, pages, modes, or
       cross-cutting runtime/protocol changes that feel like a new product phase.
   - The published library crates share this version and depend on each other with caret
     requirements, so a patch release must not break their public API. Before bumping,
     run `prek run cargo-semver-checks --all-files --hook-stage manual`. It needs
     network access and `cargo-semver-checks` at the version `mise.toml` pins. While the
     version still equals the newest crates.io release, the hook checks for changes a
     `patch` release allows. When it reports a breaking change, select `minor` instead.
     Crates without a crates.io release yet have no baseline, so the hook skips them.

1. **Version Bump**

   - Run
     `cargo run -p ag-release -- prepare X.Y.Z --date "$(TZ=America/Los_Angeles date +%F)"`.
     It moves `[workspace.package].version` and every versioned internal path dependency
     to the selected version, refreshes `Cargo.lock`, and adds the
     `## [vX.Y.Z] - YYYY-MM-DD` changelog heading below `## [Unreleased]`. The Pacific
     date follows the repository's PST/PDT release calendar.
   - Set `agentty_version` under `[extra]` in `docs/site/config.toml` to the selected
     version. The site header shows it as the version, the notice on every documentation
     page names it as the latest release, and the `docs-site-tests` hook fails while it
     differs from the workspace version. The site publishes when the bump lands, so
     until the release is out the notice names a version nobody can install and its
     source link does not resolve: say at handoff that the release tag should follow the
     merge without delay.
   - Update any other generated metadata affected by the bump. Check that no internal
     workspace dependency still pins the previous version.

1. **Changelog**

   - Fill in the new `CHANGELOG.md` entry, moving any notes still under
     `## [Unreleased]` into it.
   - Ensure content adheres to [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).
   - Add a `### Contributors` section under the new release entry with a bullet list of
     GitHub usernames (example: `- @minev-dev`).
   - Build the contributor list from commits since the previous tag and deduplicate
     names.

1. **Versioned Site Images**

   - The marketing demo (`docs/site/static/demo/demo.gif` and `demo.png`) and the
     `sessions` and `tab_tour` recordings under `docs/site/static/features/` come from
     the generators in `apps/agentty/tests/showcase/` and show the real package version
     in the top bar. After the version bump, regenerate all three GIFs with the
     `AGENTTY_MARKETING_ASSETS` command in the "Regenerate Marketing Assets" section of
     `skills/refresh-feature-recordings/references/recording.md`, then extract each
     same-named PNG poster. Follow `skills/refresh-feature-recordings/SKILL.md` and that
     page for the recording environment, frame selection, and poster extraction. Never
     record on the bare host or substitute an ad hoc container invocation. If the
     recording environment is unavailable, report each GIF and PNG still showing the
     previous version as blocked.
   - Open every other PNG under `docs/site/static/`, including the `features/` posters
     and `social-card.png`. Check for outdated information: release versions, model or
     agent names, CLI versions, dates, renamed UI, and hero text. `FeatureTest` posters
     show the fixed `v<test>` version label, so that label is current. Refresh stale
     images through their owning procedure: `skills/refresh-feature-recordings/SKILL.md`
     for feature recordings, or the `social-card.png` command in
     `docs/site/content/docs/contributing/managing-docs-with-zola.md`. Report each image
     you checked and each image you refreshed.

1. **Base Validation**

   - Run the baseline repository validations from the `prek` hook catalog in
     `.pre-commit-config.yaml`:
     - `prek run --all-files`
     - `prek run test-workspace --all-files --hook-stage manual`
     - `prek run test-doc --all-files --hook-stage manual`
   - Check the crates.io release after the version bump. Both hooks need network access:
     - `prek run package-crates --all-files --hook-stage manual` packages every
       publishable crate and builds it from its tarball, as `cargo publish` would.
     - `prek run cargo-semver-checks --all-files --hook-stage manual` confirms the
       selected bump allows every public API change.
   - Pull-request CI runs the same two hooks when a change moves the workspace version,
     and the release tag runs them again before anything is published.
   - If validation fails, fix the underlying issue and rerun the failing hook before
     handoff.

1. **Release Approval**

   - Say at handoff that the release run of the tag waits for a maintainer's approval in
     the `release` environment, twice for a stable release and once for a prerelease:
     1. The `host` job waits after the release checks, every build, and `assemble`
        passed. Its approval attests the files and publishes the GitHub release.
     1. The publishing jobs of `publish-npm`, `publish-crates-io`, and
        `publish-homebrew` then wait at the same time, and one approval starts all
        three. Approve them without delay: until then the GitHub release is out and the
        packages are not. A prerelease skips these jobs.
   - The maintainer opens the tag's `Release` run on the repository's Actions page,
     checks that its tag and commit are the intended ones, selects **Review
     deployments**, ticks `release`, and selects **Approve and deploy**. For the second
     approval, first wait until all three jobs show as waiting; one that starts to wait
     later asks again.
   - A job that is run again asks again. A rejected job, or one that waits for 30 days,
     fails the run.
   - Only the maintainer approves. Report a waiting run to them; never approve it for
     them.
