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

FROM rust:1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS builder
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

FROM debian:bookworm-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e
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
