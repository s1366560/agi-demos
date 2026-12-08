.PHONY: help init build dev dev-web dev-desktop headless test test-rust test-web lint fmt wasm export-ts bench ci clean disk-usage

help:
	@echo "MemStack Unified Rust Workspace"
	@echo "  make build        - Build memstack-host, memstack-execd, and apps/web"
	@echo "  make dev          - Start memstack-host --profile cloud on :8000"
	@echo "  make dev-web      - Start Vite dev server on :3000 (proxying :8000)"
	@echo "  make dev-desktop  - Build Rust host + web bundle and launch Electron shell"
	@echo "  make headless     - Run a quick headless smoke turn"
	@echo "  make test         - Run all Rust tests (including ts-rs export) + Web tests"
	@echo "  make lint         - Run rustfmt --check, strict clippy -D warnings, and TS typecheck"
	@echo "  make wasm         - Verify memstack-core and memstack-runtime on wasm32-unknown-unknown"
	@echo "  make export-ts    - Regenerate apps/web/src/generated/*.ts from Rust API contracts"
	@echo "  make bench        - Run real compiled latency and RSS benchmarks"
	@echo "  make ci           - Run full local CI gate"
	@echo "  make disk-usage   - Inspect workspace and target disk usage"

init:
	pnpm install

build:
	cargo build -p memstack-host -p memstack-execd
	pnpm --filter @memstack/web build
	pnpm --filter @memstack/desktop build

dev:
	cargo run -p memstack-host -- --profile cloud --bind 127.0.0.1:8000

dev-web:
	pnpm --filter @memstack/web dev

dev-desktop:
	cargo build -p memstack-host
	pnpm --filter @memstack/web build
	pnpm --filter @memstack/desktop start

headless:
	cargo run -p memstack-host -- --profile headless --prompt "Summarize workspace status"

export-ts:
	cargo test -p memstack-api --quiet

test-rust:
	cargo test --workspace --quiet

test-web:
	pnpm --filter @memstack/web test

test: test-rust test-web

wasm:
	cargo build -p memstack-core -p memstack-runtime --target wasm32-unknown-unknown

fmt:
	cargo fmt --all

lint:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	pnpm -r typecheck

bench:
	cargo test -p memstack-bench --release -- --nocapture

ci: lint wasm test bench
	pnpm --filter @memstack/web build
	@total_gz=$$(gzip -c apps/web/dist/assets/*.js | wc -c); \
	echo "Total gzipped JS bytes: $$total_gz"; \
	test "$$total_gz" -lt 512000

disk-usage:
	df -h .
	du -sh target node_modules crates apps 2>/dev/null || true

clean:
	rm -rf apps/web/dist apps/desktop/dist .memstack-data
