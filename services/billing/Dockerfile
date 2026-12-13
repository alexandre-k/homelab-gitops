# syntax=docker/dockerfile:1@sha256:572cebbc2b15e6f84c077742952674889cb63cd5e9b80abdffcbe587b6f19183
# Static musl build → distroless (no shell, no package manager), non-root.
FROM docker.io/library/rust:1-alpine@sha256:2f8c15e04967a212aa08ed42123f793030e0db65b3d5da840b54cc48ef4bd51b AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
# Dependency layer: cached until Cargo.toml / Cargo.lock change.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src static && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && rm -rf src
COPY src ./src
COPY static ./static
# Unit tests here; the PostgreSQL integration tests run in CI with a database
# (BILLING_TEST_DATABASE_URL) and skip themselves in this stage.
RUN touch src/main.rs && cargo test --release --locked && cargo build --release --locked

FROM gcr.io/distroless/static-debian12:nonroot@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab
COPY --from=build /src/target/release/billing /usr/local/bin/billing
USER 65532:65532
EXPOSE 8080 8081
ENTRYPOINT ["/usr/local/bin/billing"]
CMD ["serve"]
