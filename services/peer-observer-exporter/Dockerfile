# Build from the peer-observer chart directory:
#   podman build -f peers-api/Dockerfile -t localhost/peer-observer-peers-api:local peers-api/
#
# Standalone from the main peer-observer checkout (unlike the other five
# components) - Cargo.toml pulls `shared` straight from
# https://github.com/peer-observer/peer-observer.git as a git dependency,
# so this doesn't need to be built inside that checkout.
#
# Only needs protoc (shared/build.rs compiles the protobuf schemas) and a
# general C toolchain for shared's other dependencies - no clang/libelf/BPF
# toolchain needed here, since peers-api doesn't touch extractors/ebpf.

FROM rust:1-bookworm AS builder
RUN apt-get update && apt-get install -y --no-install-recommends \
    protobuf-compiler \
    cmake \
    pkg-config \
    libssl-dev \
    build-essential \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . .
RUN cargo build --release

FROM debian:bookworm-slim
# ca-certificates matters here now: reqwest's rustls-tls needs root certs
# available to verify any https:// connection (e.g. if ip-api.com ever
# redirects us to https).
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --no-create-home --uid 10002 peersapi
USER peersapi
COPY --from=builder /src/target/release/peers-api /usr/local/bin/peers-api
ENTRYPOINT ["/usr/local/bin/peers-api"]
