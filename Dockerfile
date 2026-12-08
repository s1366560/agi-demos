# syntax=docker/dockerfile:1.7

FROM node:22-slim AS web-builder
WORKDIR /app
RUN corepack enable && corepack prepare pnpm@10.11.0 --activate
COPY pnpm-workspace.yaml pnpm-lock.yaml ./
COPY apps/web/package.json apps/web/package.json
COPY apps/desktop/package.json apps/desktop/package.json
RUN ELECTRON_SKIP_BINARY_DOWNLOAD=1 pnpm install --frozen-lockfile
COPY apps/web apps/web
RUN pnpm --filter @memstack/web build

FROM rust:1.85-bookworm AS rust-builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY apps/host apps/host
COPY apps/execd apps/execd
COPY profiles profiles
RUN cargo build --release -p memstack-host -p memstack-execd

FROM debian:bookworm-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates bubblewrap git curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 10001 memstack
WORKDIR /srv/memstack
COPY --from=rust-builder /app/target/release/memstack-host /usr/local/bin/memstack-host
COPY --from=rust-builder /app/target/release/memstack-execd /usr/local/bin/memstack-execd
COPY --from=web-builder /app/apps/web/dist /srv/memstack/web-dist
RUN chown -R memstack:memstack /srv/memstack
USER memstack
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/memstack-host"]
CMD ["--profile", "cloud", "--bind", "0.0.0.0:8000", "--web-dist", "/srv/memstack/web-dist"]
