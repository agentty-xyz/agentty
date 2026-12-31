# Self-host image of the Sync server, `sync-server`, with its local embedding model.
#
# Build it from the repository root with the ignore file that keeps the context
# to the sources the build reads:
#
#   podman build --file container/sync-server.Containerfile \
#     --ignorefile container/sync-server.containerignore --tag sync-server .
#
# The image serves on port 8788 and chooses no store: set `SYNC_DATABASE_URL`
# or `SYNC_SQLITE` (a file under `/var/lib/sync-server`), as `sync-server serve --help`
# describes. The Rust toolchain comes from `rust-toolchain.toml`, so it has one
# pin only. The model's files are downloaded by `sync-server model fetch` at build
# time and checked against the checksums in `apps/sync/model.sha256`,
# which the binary embeds; a mismatch fails the build.
FROM debian@sha256:7b140f374b289a7c2befc338f42ebe6441b7ea838a042bbd5acbfca6ec875818 AS build

ARG TARGETARCH

ARG RUSTUP_VERSION=1.29.0
ARG RUSTUP_INIT_SHA256_AMD64=4acc9acc76d5079515b46346a485974457b5a79893cfb01112423c89aeb5aa10
ARG RUSTUP_INIT_SHA256_ARM64=9732d6c5e2a098d3521fca8145d826ae0aaa067ef2385ead08e6feac88fa5792

ENV CARGO_HOME=/usr/local/cargo \
    RUSTUP_HOME=/usr/local/rustup \
    PATH=/usr/local/cargo/bin:$PATH \
    LANG=C.UTF-8 \
    LC_ALL=C.UTF-8

RUN apt-get update && apt-get install -y --no-install-recommends \
    build-essential \
    ca-certificates \
    curl \
    pkg-config \
    && rm -rf /var/lib/apt/lists/*

# Install `rustup` from its pinned, checksum-verified release; the toolchain
# itself is installed below, from the workspace's `rust-toolchain.toml`.
RUN case "${TARGETARCH}" in \
    amd64) \
        rust_target=x86_64-unknown-linux-gnu; \
        rustup_init_sha256="${RUSTUP_INIT_SHA256_AMD64}" \
        ;; \
    arm64) \
        rust_target=aarch64-unknown-linux-gnu; \
        rustup_init_sha256="${RUSTUP_INIT_SHA256_ARM64}" \
        ;; \
    *) \
        echo "unsupported target architecture: ${TARGETARCH}" >&2; \
        exit 1 \
        ;; \
    esac \
    && readonly https_only='=https' \
    && curl --proto "${https_only}" --proto-redir "${https_only}" --fail --location --silent --show-error \
        --output /tmp/rustup-init \
        "https://static.rust-lang.org/rustup/archive/${RUSTUP_VERSION}/${rust_target}/rustup-init" \
    && echo "${rustup_init_sha256} */tmp/rustup-init" | sha256sum -c - \
    && chmod 0755 /tmp/rustup-init \
    && /tmp/rustup-init -y --profile minimal --default-toolchain none \
    && rm /tmp/rustup-init

WORKDIR /src

COPY rust-toolchain.toml ./
RUN rustup toolchain install --profile minimal --no-self-update

COPY . .

# The `dist` profile is the one the release binaries use, and like them the
# binary gets only the features it selects, not those of the whole workspace.
RUN CARGO_RESOLVER_FEATURE_UNIFICATION=selected \
    cargo build --locked --profile dist --package sync-server \
    && install -D -m 0755 target/dist/sync-server /out/sync-server

# Download and verify the model with the binary just built.
FROM debian@sha256:7b140f374b289a7c2befc338f42ebe6441b7ea838a042bbd5acbfca6ec875818 AS model

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=build /out/sync-server /usr/local/bin/sync-server
RUN sync-server model fetch --model-dir /model

FROM debian@sha256:7b140f374b289a7c2befc338f42ebe6441b7ea838a042bbd5acbfca6ec875818

LABEL org.opencontainers.image.source="https://github.com/agentty-xyz/agentty" \
      org.opencontainers.image.description="Self-hosted Sync server for agents, served over MCP" \
      org.opencontainers.image.licenses="Apache-2.0"

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --uid 10001 --user-group --no-create-home --shell /usr/sbin/nologin sync-server \
    && install -d -o sync-server -g sync-server /var/lib/sync-server

COPY --from=build /out/sync-server /usr/local/bin/sync-server
COPY --from=model /model /usr/share/sync-server/model

ENV SYNC_LISTEN=0.0.0.0:8788 \
    SYNC_MODEL_DIR=/usr/share/sync-server/model

USER sync-server
WORKDIR /var/lib/sync-server
VOLUME /var/lib/sync-server
EXPOSE 8788

ENTRYPOINT ["sync-server"]
CMD ["serve"]
