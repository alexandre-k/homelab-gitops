# syntax=docker/dockerfile:1
# Static musl build → distroless (no shell, no package manager), non-root.
# One image, two workloads: `serve` (product-research) and `gateway` (ai-bridge/llm-gateway).
FROM docker.io/library/rust:1-alpine AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
# Dependency layer: cached until Cargo.toml / Cargo.lock change.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src static && echo 'fn main() {}' > src/main.rs && cargo build --release --locked && rm -rf src
COPY src ./src
COPY static ./static
RUN touch src/main.rs && cargo test --release --locked && cargo build --release --locked

FROM gcr.io/distroless/static-debian12:nonroot
COPY --from=build /src/target/release/product-research /usr/local/bin/product-research
USER 65532:65532
EXPOSE 8080
ENTRYPOINT ["/usr/local/bin/product-research"]
CMD ["serve"]
