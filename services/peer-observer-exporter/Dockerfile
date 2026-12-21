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

FROM rust:1-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS builder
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

FROM debian:bookworm-slim@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c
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
