# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Liana in the browser (alexandre-k/liana, web/README.md): Liana's GUI (web/app) and the wallet
# daemon worker (web/core), compiled to WebAssembly, served by unprivileged nginx with a
# GET-only proxy to bitcoind's REST interface and a broadcast proxy (nginx.conf, broadcast.js).
# The liana commit is pinned in LIANA_REF (written by the deploy-web.yml of alexandre-k/liana on
# each push to its master); the build workflow passes it in.
FROM docker.io/library/rust:1.100-bookworm@sha256:ee8a3230f0354f37138a93947f3e75893448215e160623e125340aa2da114b1d AS build
ARG LIANA_REPO=https://github.com/alexandre-k/liana.git
ARG LIANA_REF
# liana's rust-toolchain.toml also lists Windows and macOS targets; use the image's toolchain
# (same version) so they are not downloaded.
ENV RUSTUP_TOOLCHAIN=1.90.0
RUN test -n "$LIANA_REF" \
 && rustup target add wasm32-unknown-unknown wasm32-wasip1 \
 && cargo install wasm-bindgen-cli --version 0.2.129 --locked
# wasi-sdk: clang and libc headers for the C dependencies (secp256k1, SQLite) of both targets.
ARG WASI_SDK_VERSION=25.0
ARG WASI_SDK_SHA256=52640dde13599bf127a95499e61d6d640256119456d1af8897ab6725bcf3d89c
RUN curl -sSfL -o /tmp/wasi-sdk.tgz \
      "https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-${WASI_SDK_VERSION%%.*}/wasi-sdk-${WASI_SDK_VERSION}-x86_64-linux.tar.gz" \
 && echo "${WASI_SDK_SHA256}  /tmp/wasi-sdk.tgz" | sha256sum -c - \
 && tar xzf /tmp/wasi-sdk.tgz -C /opt && rm /tmp/wasi-sdk.tgz
ENV WASI_SDK=/opt/wasi-sdk-25.0-x86_64-linux
# binaryen's wasm-opt (static binary).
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
WORKDIR /src/liana/web
# Network of the node this app talks to (apps/bitcoind is mainnet); build.sh writes it into
# index.html's liana-network meta tag.
ENV LIANA_NETWORK=bitcoin
# Backup file to iCloud Drive or Proton Drive (share sheet / save dialog): every browser.
ENV LIANA_ICLOUD_BACKUP=on
# Google Drive backup: the OAuth client ID (public, written into index.html) comes from
# services/liana-web/google-client-id. Empty: the feature is hidden in the app.
COPY google-client-id /tmp/google-client-id
# build.sh builds without --locked, so check both lock files first.
RUN (cd app && cargo metadata --locked --format-version 1 >/dev/null) \
 && (cd core && cargo metadata --locked --format-version 1 >/dev/null) \
 && LIANA_GOOGLE_CLIENT_ID="$(tr -d '[:space:]' < /tmp/google-client-id)" sh app/build.sh \
 && cp -r app/dist /dist && cp scripts/gdrive-token.js /gdrive-token.js \
 && find /dist -type f \( -name '*.wasm' -o -name '*.js' \) -exec gzip -9 -k -n {} + \
 && grep -q '<meta name="liana-network" content="bitcoin">' /dist/index.html

FROM docker.io/nginxinc/nginx-unprivileged:1.31-alpine@sha256:b5047b9b76845eac124358373c6852377c52e4b05834a47647e955dd91cb8f1e
# njs ships with the official image, and the CA bundle is needed for ngx.fetch to Google;
# fail the build if either ever changes.
RUN test -f /etc/nginx/modules/ngx_http_js_module.so && test -s /etc/ssl/certs/ca-certificates.crt
COPY nginx.conf /etc/nginx/nginx.conf
COPY broadcast.js /etc/nginx/njs/broadcast.js
# Reference Google token endpoints from the same liana commit (web/scripts/gdrive-token.js).
COPY --from=build /gdrive-token.js /etc/nginx/njs/gdrive-token.js
COPY --from=build /dist /usr/share/nginx/html
USER 101:101
EXPOSE 8080
