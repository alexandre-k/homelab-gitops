# syntax=docker/dockerfile:1
# Liana in the browser (alexandre-k/liana, web/README.md): the liana-ui spike compiled to
# WebAssembly, served as static files by unprivileged nginx. The liana commit is pinned in
# LIANA_REF; the build workflow passes it in, so a bump of that file is a new image.
FROM docker.io/library/rust:1.90-bookworm AS build
ARG LIANA_REPO=https://github.com/alexandre-k/liana.git
ARG LIANA_REF
# liana's rust-toolchain.toml also lists Windows and macOS targets; use the image's toolchain
# (same version) so they are not downloaded.
ENV RUSTUP_TOOLCHAIN=1.90.0
# secp256k1-sys compiles C for wasm32 with clang (gcc has no wasm target).
RUN apt-get update && apt-get install -y --no-install-recommends clang \
 && rm -rf /var/lib/apt/lists/*
RUN test -n "$LIANA_REF" \
 && rustup target add wasm32-unknown-unknown \
 && cargo install wasm-bindgen-cli --version 0.2.129 --locked
# binaryen's wasm-opt for web/ui/build.sh (static binary, checksum pinned).
ARG BINARYEN_VERSION=version_123
ARG BINARYEN_SHA256=e959f2170af4c20c552e9de3a0253704d6a9d2766e8fdb88e4d6ac4bae9388fe
RUN curl -sSfL -o /tmp/binaryen.tgz \
      "https://github.com/WebAssembly/binaryen/releases/download/${BINARYEN_VERSION}/binaryen-${BINARYEN_VERSION}-x86_64-linux.tar.gz" \
 && echo "${BINARYEN_SHA256}  /tmp/binaryen.tgz" | sha256sum -c - \
 && tar xzf /tmp/binaryen.tgz -C /tmp \
 && install -m 0755 "/tmp/binaryen-${BINARYEN_VERSION}/bin/wasm-opt" /usr/local/bin/wasm-opt \
 && rm -rf /tmp/binaryen*
WORKDIR /src
RUN git init -q liana && cd liana \
 && git fetch -q --depth 1 "$LIANA_REPO" "$LIANA_REF" && git checkout -q FETCH_HEAD
WORKDIR /src/liana/web/ui
# build.sh: cargo build (release, LTO), wasm-bindgen, wasm-opt -O3, into web/ui/dist.
# --locked would be ignored by the script, so check the lock file first.
RUN cargo metadata --locked --format-version 1 >/dev/null \
 && sh build.sh && cp -r dist /dist

FROM docker.io/nginxinc/nginx-unprivileged:1.29-alpine
COPY nginx.conf /etc/nginx/conf.d/default.conf
COPY --from=build /dist /usr/share/nginx/html
USER 101:101
EXPOSE 8080
