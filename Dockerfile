# syntax=docker/dockerfile:1.7

FROM node:26-slim AS web-builder
WORKDIR /app
RUN npm install -g pnpm@12.30.1 --no-audit --no-fund
COPY pnpm-workspace.yaml pnpm-lock.yaml ./
# Preserve workspace-relative paths for optional UI, QuickJS and contract packages.
RUN --mount=type=bind,target=/source \
    cd /source && find apps/web apps/desktop packages plugins -name package.json \
        -exec cp --parents -t /app/ '{}' +
RUN ELECTRON_SKIP_BINARY_DOWNLOAD=1 pnpm install --frozen-lockfile
COPY apps/web apps/web
COPY packages packages
COPY plugins plugins
RUN pnpm --filter @agistack/web build

FROM rust:1.100.1-trixie AS rust-builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY apps/host apps/host
COPY apps/plugin-host apps/plugin-host
COPY apps/execd apps/execd
COPY apps/browser-mcp apps/browser-mcp
COPY apps/cua-mcp apps/cua-mcp
COPY apps/lsp-mcp apps/lsp-mcp
COPY apps/guest-adapters apps/guest-adapters
COPY apps/operator apps/operator
COPY tests tests
COPY plugins plugins
COPY schemas schemas
COPY profiles profiles
RUN cargo build --locked --release -p agistack-host -p agistack-plugin-host -p agistack-execd

FROM debian:trixie-slim AS runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates bubblewrap git curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd -m -u 10001 agistack
WORKDIR /srv/agistack
COPY --from=rust-builder /app/target/release/agistack-host /usr/local/bin/agistack-host
COPY --from=rust-builder /app/target/release/agistack-plugin-host /usr/local/bin/agistack-plugin-host
COPY --from=rust-builder /app/target/release/agistack-execd /usr/local/bin/agistack-execd
COPY --from=web-builder /app/apps/web/dist /srv/agistack/web-dist
RUN chown -R agistack:agistack /srv/agistack
USER agistack
EXPOSE 8000
ENTRYPOINT ["/usr/local/bin/agistack-host"]
CMD ["--profile", "cloud", "--bind", "0.0.0.0:8000", "--web-dist", "/srv/agistack/web-dist"]
