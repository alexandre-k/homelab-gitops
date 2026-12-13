# Build context = a bitcoin/bitcoin source checkout with patches already applied
# (see .github/workflows/build-bitcoin.yaml).

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS build

RUN apt-get update && apt-get install -y --no-install-recommends \
      build-essential cmake pkgconf python3 \
      libevent-dev libboost-dev libsqlite3-dev libzmq3-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . .

RUN cmake -B build \
      -DCMAKE_BUILD_TYPE=Release \
      -DBUILD_GUI=OFF \
      -DBUILD_TESTS=OFF \
      -DBUILD_BENCH=OFF \
      -DBUILD_FUZZ_BINARY=OFF \
      -DENABLE_IPC=OFF \
      -DWITH_ZMQ=ON \
      -DENABLE_WALLET=ON \
    && cmake --build build -j"$(nproc)" \
    && cmake --install build --prefix /opt/bitcoin --strip

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0

RUN apt-get update && apt-get install -y --no-install-recommends \
      libevent-2.1-7t64 libevent-pthreads-2.1-7t64 libsqlite3-0 libzmq5 ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd -g 1000 bitcoin \
    && useradd -u 1000 -g bitcoin -m -d /home/bitcoin bitcoin

COPY --from=build /opt/bitcoin/bin/ /usr/local/bin/

USER bitcoin
VOLUME ["/data"]
EXPOSE 8332 8333
ENTRYPOINT []
CMD ["bitcoind", "-datadir=/data", "-printtoconsole"]
