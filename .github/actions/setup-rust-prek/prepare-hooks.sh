#!/usr/bin/env bash
# Clone the hook repositories and prepare the environments of the named hooks,
# or of every hook, before a job runs one. Usage: prepare-hooks.sh [HOOK]...
#
# `prek` does the same on its first run, but gives up at the first failed
# download. Four attempts outlast a short outage of the host; a repository that
# was cloned is kept between them.
set -euo pipefail

for delay in 15 30 60; do
  if prek prepare-hooks "$@"; then
    exit 0
  fi
  echo "::warning::Preparing the hooks failed; trying again in $delay seconds."
  sleep "$delay"
done

prek prepare-hooks "$@"
