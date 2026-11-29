#!/usr/bin/env bash
# Bash preserves Cargo environment names containing hyphens; dash drops them.
# Preserve Cargo's compiler arguments and failures, with an optional shared cache.
#
# sccache shares a result between checkouts only when its server lists each
# checkout root as a base directory. The server reads that list once, at startup,
# so this wrapper restarts it to add its own checkout. A checkout is registered by
# its own wrapper only, which applies `relocatable` to everything compiled in it.
root="${BASH_SOURCE[0]%/.cargo/rustc-wrapper.sh}"
state="${TMPDIR:-/tmp}/sccache-base-directories"

# Sources inside this checkout go through the cache only when Cargo remaps the
# root out of the result (`trim-paths`), so that another checkout can reuse it.
# Coverage and debugger builds keep absolute paths and compile directly.
relocatable() {
    local argument
    # Cargo's inherited `PWD` can name this directory through a symbolic link.
    cd -P . 2>/dev/null || true
    if [[ "$PWD/" != "$root/"* ]]; then
        return 0
    fi
    for argument in "$@"; do
        if [[ "$argument" == "--remap-path-prefix=$root=." ]]; then
            return 0
        fi
    done
    return 1
}

server_report() {
    sccache --show-stats --stats-format=json 2>/dev/null
}

# Whether the given server report lists this checkout as a base directory.
registered() {
    local report="$1"
    [[ "$report" == *'"basedirs":['*"\"$root/\""* ]]
}

# Restarts the server with this checkout added to the base directories in the
# given report that still exist.
restart_server() {
    local report="$1" directories="$root" directory listed
    local list_start='"basedirs":[' quote='"' separator='","'
    listed=${report##*"$list_start"}
    listed=${listed%%]*}
    listed=${listed#"$quote"}
    listed=${listed%"$quote"}
    while [[ -n "$listed" ]]; do
        directory=${listed%%"$separator"*}
        if [[ "$listed" == *"$separator"* ]]; then
            listed=${listed#*"$separator"}
        else
            listed=""
        fi
        directory=${directory%/}
        if [[ -d "$directory" && "$directory" != "$root" ]]; then
            directories+=":$directory"
        fi
    done
    sccache --stop-server >/dev/null 2>&1
    SCCACHE_BASEDIRS="$directories" sccache --start-server >/dev/null 2>&1
}

# Whether restarts failed to register a checkout in the last five minutes.
restart_failed_recently() {
    [[ -n "$(find "$state.failed" -mmin -5 2>/dev/null)" ]]
}

# Registers this checkout. Cargo runs compiler calls in parallel, so a lock lets
# one of them restart the server while the others wait for the result.
register() {
    local attempt=0 report unlockable=0
    until mkdir "$state.lock" 2>/dev/null; do
        if [[ ! -d "$state.lock" ]]; then
            # The holder released the lock just now, or it cannot exist here.
            if ((++unlockable == 3)); then
                return 1
            fi
            continue
        fi
        # A lock older than a minute lost its holder. Give up on one that
        # cannot be removed.
        if [[ -n "$(find "$state.lock" -maxdepth 0 -mmin +1 2>/dev/null)" ]]; then
            rmdir "$state.lock" 2>/dev/null || return 1
            continue
        fi
        # A restart takes a fraction of a second; five seconds means trouble.
        if ((attempt++ == 50)); then
            return 1
        fi
        sleep 0.1
    done
    trap 'rmdir "$state.lock" 2>/dev/null' EXIT
    # Another client can start a server without the list between the stop and
    # the start, so check the result and try again. Record a restart that keeps
    # failing, so that the compiler calls waiting for the lock and the next
    # ones leave the server alone.
    attempt=0
    until report="$(server_report)" && registered "$report"; do
        if restart_failed_recently; then
            break
        fi
        if ((attempt++ == 3)); then
            { : >"$state.failed"; } 2>/dev/null
            break
        fi
        restart_server "$report"
    done
    rmdir "$state.lock" 2>/dev/null
    trap - EXIT
    registered "$report"
}

# Whether this call may restart the server that sent the given report. The
# server has to report its base directories, and the root has to fit in that
# list. This process has to be able to write the local cache: a sandboxed
# session cannot, and a server it started would serve every checkout from
# inside that sandbox. The server a restart starts has to leave base
# directories out of Rust results. Restarts that did not help are not repeated
# for five minutes.
registrable() {
    local report="$1" cache location='"cache_location":"Local disk: \"'
    [[ "$report" == *'"basedirs":['* && "$report" == *"$location"* ]] || return 1
    [[ -d "$root" && "$root" == /* && "$root" != *[]\"\\:]* ]] || return 1
    cache=${report#*"$location"}
    [[ -w "${cache%%\\\"*}" ]] || return 1
    shares_rust_results || return 1
    ! restart_failed_recently
}

# Whether a restart starts sccache 0.20 or newer. Versions from 0.14 report base
# directories but key Rust compilations on absolute paths, so registering with
# them only restarts the server. The server a restart starts is the one on
# `PATH`, which can be newer than the running one right after an upgrade.
shares_rust_results() {
    local version major minor
    version="$(sccache --version 2>/dev/null)" || return 1
    version=${version#sccache }
    major=${version%%.*}
    minor=${version#*.}
    minor=${minor%%.*}
    [[ "$major" =~ ^[0-9]+$ && "$minor" =~ ^[0-9]+$ ]] || return 1
    ((major > 0 || minor >= 20))
}

# Names the files of the workspace crate being compiled. sccache 0.20 reuses
# what an earlier compile with the same environment found the crate reads, as
# long as those files are unchanged, and a new file that only a macro reads,
# such as a migration that `sqlx::migrate!` embeds, does not change them. This
# value is in that environment but not in the cache key, so a new file makes
# sccache look again without keeping checkouts from sharing results.
crate_files() {
    [[ -n "${CARGO_MANIFEST_DIR:-}" && "$CARGO_MANIFEST_DIR/" == "$root/"* ]] || return 0
    (cd "$CARGO_MANIFEST_DIR" 2>/dev/null && find . -type f 2>/dev/null | LC_ALL=C sort | cksum)
}

# Succeeds when the cache can take this compiler call. A checkout that cannot
# be registered uses the cache as it is.
cache_available() {
    local report
    command -v sccache >/dev/null 2>&1 || return 1
    report="$(server_report)" || return 1
    if registered "$report" || { registrable "$report" && register; }; then
        return 0
    fi
    sccache --dist-status >/dev/null 2>&1
}

if relocatable "$@" && cache_available; then
    # Cache workspace crates too, keep each checkout's own result for a crate that
    # embeds its manifest path, and compile locally when the server restarts.
    AGENTTY_CRATE_FILES="$(crate_files)" \
        SCCACHE_ALLOW_INCREMENTAL=cache \
        SCCACHE_BASEDIRS_VERBATIM_ENV_DEPS=CARGO_MANIFEST_DIR,CARGO_MANIFEST_PATH \
        SCCACHE_IGNORE_SERVER_IO_ERROR=1 \
        sccache "$@"
    cache_status=$?
    # sccache reports fatal server errors (such as a deleted TMPDIR) as -2/254.
    if [[ "$cache_status" -ne 254 ]]; then
        exit "$cache_status"
    fi
    echo "rustc-wrapper: sccache failed; retrying the compiler directly" >&2
fi
exec "$@"
