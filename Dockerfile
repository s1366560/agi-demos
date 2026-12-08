# syntax=docker/dockerfile:1.7

FROM node:22-slim AS web-builder
WORKDIR /app
RUN corepack enable && corepack prepare pnpm@12.21.0 --activate
COPY pnpm-workspace.yaml pnpm-lock.yaml ./
COPY apps/web/package.json apps/web/package.json
COPY apps/desktop/package.json apps/desktop/package.json
RUN ELECTRON_SKIP_BINARY_DOWNLOAD=1 pnpm install --frozen-lockfile
COPY apps/web apps/web
RUN pnpm --filter @agistack/web build

FROM rust:1.85-bookworm AS rust-builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY apps/host apps/host
COPY apps/execd apps/execd
COPY profiles profiles
RUN cargo build --release -p agistack-host -p agistack-execd

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates bubblewrap git curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 10001 agistack
WORKDIR /srv/agistack
COPY --from=rust-builder /app/target/release/agistack-host /usr/local/bin/agistack-host
COPY --from=rust-builder /app/target/release/agistack-execd /usr/local/bin/agistack-execd
COPY --from=web-builder /app/apps/web/dist /srv/agistack/web-dist
RUN chown -R agistack:agistack /srv/agistack
USER agistack
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/agistack-host"]
CMD ["--profile", "cloud", "--bind", "0.0.0.0:8000", "--web-dist", "/srv/agistack/web-dist"]
