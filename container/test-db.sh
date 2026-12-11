#!/usr/bin/env bash
# Start or stop the throwaway Postgres with pgvector that the database tests
# connect to. Usage: container/test-db.sh start|stop
#
# The server listens on loopback port 54330 and keeps its data in memory, so
# `stop` removes the container and every database in it. `start` is
# idempotent, and it replaces a running container that another image started,
# so a moved pin takes effect at the next run. Podman is used when installed,
# Docker otherwise.
set -euo pipefail

# Postgres 17 with pgvector 0.8.0, pinned by digest.
image="docker.io/pgvector/pgvector:0.8.0-pg17-bookworm@sha256:40b404964359299eefdd5f8518facf1886c562848cf4de13b6eaf91cb70c2b87"
container="agentty-test-db"
port="54330"

if command -v podman > /dev/null; then
  engine=podman
elif command -v docker > /dev/null; then
  engine=docker
else
  echo "the test Postgres needs Podman or Docker, and neither is installed" >&2
  exit 1
fi

running() {
  "$engine" ps --quiet --filter "name=^${container}\$"
}

remove() {
  if [[ -n "$("$engine" ps --all --quiet --filter "name=^${container}\$")" ]]; then
    "$engine" rm --force "$container" > /dev/null
  fi
}

# Concurrent runs, such as two worktrees starting the server together, take
# turns: the lock is a directory, which `mkdir` creates atomically, and it names
# the process that holds it so a crashed holder does not block the next run.
lock="${TMPDIR:-/tmp}/${container}.lock"

lock_acquire() {
  for _ in $(seq 120); do
    if mkdir "$lock" 2> /dev/null; then
      echo $$ > "$lock/pid"
      return 0
    fi
    holder="$(cat "$lock/pid" 2> /dev/null || true)"
    if [[ -n "$holder" ]] && ! kill -0 "$holder" 2> /dev/null; then
      rm -rf "$lock"
    fi
    sleep 1
  done
  echo "another run holds $lock" >&2
  return 1
}

start() {
  lock_acquire
  trap 'rm -rf "$lock"' EXIT
  if [[ -n "$(running)" ]] \
    && [[ "$("$engine" inspect --format '{{ index .Config.Labels "agentty.image" }}' "$container")" != "$image" ]]; then
    remove
  fi
  if [[ -z "$(running)" ]]; then
    remove
    "$engine" run --detach --rm --name "$container" \
      --label "agentty.image=$image" \
      --publish "127.0.0.1:${port}:5432" \
      --env POSTGRES_PASSWORD=postgres --tmpfs /var/lib/postgresql/data \
      "$image" \
      -c fsync=off -c synchronous_commit=off -c full_page_writes=off -c max_connections=300 \
      > /dev/null
  fi
  for _ in $(seq 60); do
    if [[ -z "$(running)" ]]; then
      echo "the test Postgres in container ${container} stopped while starting" >&2
      return 1
    fi
    if "$engine" exec "$container" pg_isready --quiet --host 127.0.0.1 --username postgres; then
      return 0
    fi
    sleep 1
  done
  echo "the test Postgres in container ${container} did not accept connections within 60 seconds" >&2
  return 1
}

case "${1:-}" in
  start) start ;;
  stop) remove ;;
  *)
    echo "usage: container/test-db.sh start|stop" >&2
    exit 2
    ;;
esac
