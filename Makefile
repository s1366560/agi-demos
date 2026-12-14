.PHONY: help init build dev dev-web dev-desktop headless test test-rust test-web lint fmt wasm export-ts bench ci clean disk-usage

help:
	@echo "AGI Stack Unified Rust Workspace"
	@echo "  make build        - Build agistack-host, agistack-execd, and apps/web"
	@echo "  make dev          - Start agistack-host --profile cloud on :8000"
	@echo "  make dev-web      - Start Vite dev server on :3000 (proxying :8000)"
	@echo "  make dev-desktop  - Build Rust host + web bundle and launch Electron shell"
	@echo "  make headless     - Run a quick headless smoke turn"
	@echo "  make test         - Run all Rust tests (including ts-rs export) + Web tests"
	@echo "  make lint         - Run rustfmt --check, strict clippy -D warnings, and TS typecheck"
	@echo "  make wasm         - Verify agistack-core and agistack-runtime on wasm32-unknown-unknown"
	@echo "  make export-ts    - Regenerate apps/web/src/generated/*.ts from Rust API contracts"
	@echo "  make bench        - Run real compiled latency and RSS benchmarks"
	@echo "  make ci           - Run full local CI gate"
	@echo "  make disk-usage   - Inspect workspace and target disk usage"

init:
	pnpm install

build:
	cargo build -p agistack-host -p agistack-execd -p agistack-browser-mcp -p agistack-cua-mcp
	pnpm --filter @agistack/web build
	pnpm --filter @agistack/desktop build

dev:
	cargo run -p agistack-host -- --profile cloud --bind 127.0.0.1:8000 $(DEV_HOST_ARGS)

dev-web:
	pnpm --filter @agistack/web dev

dev-desktop:
	cargo build -p agistack-host
	pnpm --filter @agistack/web build
	pnpm --filter @agistack/desktop start $(DEV_DESKTOP_ARGS)

headless:
	cargo run -p agistack-host -- --profile headless --prompt "Summarize workspace status"

export-ts:
	rm -f apps/web/src/generated/*.ts
	cargo test -p agistack-contracts -p agistack-api -p agistack-bot-protocol --lib export_bindings --quiet

test-rust:
	cargo test --workspace --quiet

test-web:
	pnpm --filter @agistack/web test

test: test-rust test-web

wasm:
	cargo build -p agistack-core -p agistack-runtime --target wasm32-unknown-unknown

fmt:
	cargo fmt --all

lint:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	pnpm -r typecheck

bench:
	cargo test -p agistack-bench --release -- --nocapture

ci: lint wasm test bench
	pnpm --filter @agistack/web build
	@total_gz=$$(gzip -c apps/web/dist/assets/*.js | wc -c); \
	echo "Total gzipped JS bytes: $$total_gz"; \
	test "$$total_gz" -lt 512000

disk-usage:
	df -h .
	du -sh target node_modules crates apps 2>/dev/null || true

clean:
	rm -rf apps/web/dist apps/desktop/dist .agistack-data
