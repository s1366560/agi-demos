.PHONY: help init build dev dev-web dev-desktop headless plugin-seeds plugin-local test test-rust test-web test-quickjs test-plugin-cli test-plugin-packages test-plugin-clients lint fmt wasm export-ts check-export-ts check-workspace check-plugins check-arch bench ci clean disk-usage

help:
	@echo "AGI Stack Unified Rust Workspace"
	@echo "  make build        - Build agistack-host, agistack-execd, and apps/web"
	@echo "  make dev          - Start agistack-host --profile cloud on :8000"
	@echo "  make dev-web      - Start Vite dev server on :3000 (proxying :8000)"
	@echo "  make dev-desktop  - Build Rust host + web bundle and launch Electron shell"
	@echo "  make plugin-local PLUGIN=<id|directory|all> - Sign and publish to this worktree's local market"
	@echo "  Add LOCAL_MARKET=1 to make dev or make dev-desktop to use isolated development profiles"
	@echo "  make plugin-seeds - Build signed default packages in isolated development profiles"
	@echo "  make headless     - Run a quick headless smoke turn"
	@echo "  make test         - Run all Rust tests (including ts-rs export) + Web tests"
	@echo "  make test-plugin-cli - Build, sign and install external projects with the CLI"
	@echo "  make test-plugin-packages - Exercise signed packages in disposable profiles"
	@echo "  make test-plugin-clients - Verify the production SPA in Chrome and Electron"
	@echo "  make lint         - Run rustfmt --check, strict clippy -D warnings, TS typecheck, and arch guards"
	@echo "  make wasm         - Build the wasm32 core and run the SDK guest through Node and Wasmtime"
	@echo "  make export-ts    - Regenerate platform and plugin DTOs from Rust"
	@echo "  make check-export-ts - Check generated DTOs and repeatability without updating files"
	@echo "  make check-plugins - Check Rust and frontend package boundaries"
	@echo "  make check-arch   - Check workspace architectural invariants (LoC, purity, CSS tokens, zero-emoji)"
	@echo "  make bench        - Run real compiled latency and RSS benchmarks"
	@echo "  make ci           - Run full local CI gate"
	@echo "  make disk-usage   - Inspect workspace and target disk usage"

init:
	pnpm install

build: check-workspace
	cargo build -p agistack-host -p agistack-execd -p agistack-browser-mcp -p agistack-cua-mcp -p agistack-lsp-mcp
	pnpm --filter @agistack/web build
	pnpm --filter @agistack/desktop build

dev:
ifeq ($(LOCAL_MARKET),1)
	cargo build --locked -p agistack-host
	node scripts/plugin-local.mjs cloud $(DEV_HOST_ARGS)
else
	cargo run -p agistack-host -- --profile cloud --bind 127.0.0.1:8000 $(DEV_HOST_ARGS)
endif

dev-web:
	pnpm --filter @agistack/web dev

dev-desktop:
	cargo build -p agistack-host
	pnpm --filter @agistack/web build
ifeq ($(LOCAL_MARKET),1)
	node scripts/plugin-local.mjs desktop $(DEV_DESKTOP_ARGS)
else
	pnpm --filter @agistack/desktop start $(DEV_DESKTOP_ARGS)
endif

plugin-local:
	cargo build --locked -p agistack-host
	node scripts/plugin-local.mjs publish

plugin-seeds:
	cargo build --locked -p agistack-host
	node scripts/plugin-seeds.mjs

headless:
	cargo build --locked -p agistack-host
	node scripts/headless.mjs

export-ts:
	node scripts/export-ts.mjs

check-export-ts:
	node scripts/export-ts.mjs --check

check-workspace:
	node scripts/plugin-workspace.mjs

check-plugins: check-workspace
	node --test scripts/plugin-workspace.test.mjs
	pnpm --filter @agistack/web check:plugins

check-arch:
	node scripts/check-arch-constraints.mjs

test-rust: check-workspace check-export-ts
	node --test scripts/*.test.mjs
	cargo test --workspace --quiet

test-web:
	pnpm --filter @agistack/web test

test-plugin-cli:
	cargo build --locked -p agistack-host
	cargo test --locked -p agistack-host --test plugin_cli
	node --test tests/e2e/plugin_cli.mjs scripts/lib/plugin-local.test.mjs

test-plugin-packages:
	cargo build --locked -p agistack-host -p agistack-browser-mcp -p agistack-cua-mcp -p agistack-lsp-mcp
	node --test --test-concurrency=2 tests/e2e/plugin_profiles.mjs tests/e2e/plugin_workspace.mjs tests/e2e/plugin_tasks.mjs tests/e2e/plugin_market.mjs tests/e2e/plugin_local_market.mjs tests/e2e/plugin_subagents.mjs tests/e2e/plugin_deliverables.mjs tests/e2e/plugin_first_boot.mjs
	node --test --test-name-pattern=T2-CORE-07 tests/e2e/tiers/tier2_core_store.test.mjs

test-plugin-clients:
	cargo build --locked -p agistack-host
	pnpm --filter @agistack/web build
	pnpm --filter @agistack/desktop build
	node --test --test-concurrency=1 apps/web/scripts/plugin-browser.mjs tests/e2e/plugin_ui_upgrade.mjs tests/e2e/plugin_local_market_ui.mjs tests/e2e/plugin_first_boot_ui.mjs tests/e2e/plugin_rightbar.mjs

test-quickjs:
	pnpm --filter @agistack/plugin-sdk test:quickjs

test: test-rust test-web test-quickjs

wasm:
	cargo build -p agistack-observability --features in-host
	cargo build -p agistack-core -p agistack-runtime -p agistack-plugin-abi --target wasm32-unknown-unknown
	cargo build -p agistack-plugin-sdk -p agistack-observability -p agistack-plugin-tools -p agistack-subagent-team-plugin -p agistack-deliverables -p agistack-plan-todo -p agistack-ptc-wasm-plugin -p agistack-cua-plugin -p agistack-memory-graph-plugin -p agistack-orchestration-plugin -p agistack-skills-rules-plugin -p agistack-workflows-plugin -p agistack-bot-agent-bridge -p agistack-bot -p agistack-bot-acp -p agistack-tools-workspace -p agistack-mcp-plugin -p agistack-dev-workspace -p agistack-llm-router -p agistack-agent-runtime --no-default-features --target wasm32-unknown-unknown
	node --test plugins/agistack.observability/tests/guest.mjs
	AGISTACK_TEST_GUEST="$$(cd "$${CARGO_TARGET_DIR:-target}" && pwd)/wasm32-unknown-unknown/debug/agistack_observability.wasm" cargo test -p agistack-plugins --test wasm_module_guest -- --ignored

fmt:
	cargo fmt --all

lint:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	pnpm -r typecheck
	$(MAKE) check-arch

bench:
	cargo build -p agistack-bench-guest --release --target wasm32-unknown-unknown --no-default-features
	AGISTACK_BENCH_GUEST="$$(cd "$${CARGO_TARGET_DIR:-target}" && pwd)/wasm32-unknown-unknown/release/agistack_bench_guest.wasm" cargo test -p agistack-bench --release -- --include-ignored --nocapture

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
