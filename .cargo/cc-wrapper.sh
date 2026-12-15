#!/usr/bin/env bash
# Build scripts reach this wrapper as `HOST_CC` (see `.cargo/compiler-cache.toml`). It
# sends their C and assembly compiles, such as `aws-lc-sys`'s, through the
# optional shared compiler cache, which does not see them through the rustc
# wrapper. It runs the compiler `CC` names, or `cc`, and preserves the
# compiler's arguments and failures. The cache returns an object as it was
# compiled, so one is reusable from another checkout only when its sources lie
# outside the checkout, as Cargo's registry does: no workspace crate compiles C.
read -ra compiler <<<"${CC:-cc}"

# A `CC` that already names the cache needs no second one.
if [[ "${compiler[0]##*/}" != sccache ]] && command -v sccache >/dev/null 2>&1; then
    SCCACHE_IGNORE_SERVER_IO_ERROR=1 sccache "${compiler[@]}" "$@"
    cache_status=$?
    # sccache reports fatal server errors (such as a deleted TMPDIR) as -2/254.
    if [[ "$cache_status" -ne 254 ]]; then
        exit "$cache_status"
    fi
    echo "cc-wrapper: sccache failed; retrying the compiler directly" >&2
fi
exec "${compiler[@]}" "$@"
