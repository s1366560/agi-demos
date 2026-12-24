.PHONY: help init build build-operator generate-crds dev dev-web dev-desktop headless plugin-seeds plugin-local test test-rust test-scripts-node test-k8s test-web test-desktop test-quickjs test-plugin-cli test-plugin-process-native test-plugin-packages test-plugin-clients test-plugin-desktop-dual test-plugin-desktop-public test-plugin-cloud-public test-plugin-standalone test-plugin-history test-plugin-soak test-plugin-delivery lint fmt wasm export-ts check-export-ts check-workspace check-plugins check-arch bench ci ci-plan clean disk-usage

# The Host resolves the worker alongside its own executable, including CLI checks.
HOST_PACKAGES := -p agistack-host -p agistack-plugin-host
MCP_PACKAGES := -p agistack-browser-mcp -p agistack-cua-mcp -p agistack-lsp-mcp
PURE_NODE_SCRIPT_TESTS := $(filter-out scripts/plugin-workspace.test.mjs scripts/export-ts.test.mjs scripts/plugin-governance.test.mjs,$(wildcard scripts/*.test.mjs)) scripts/lib/css-hygiene.test.mjs $(filter-out scripts/plugin-governance/inventory-deps.test.mjs scripts/plugin-governance/policy-parity.test.mjs,$(wildcard scripts/plugin-governance/*.test.mjs)) tests/e2e/cua/window_filter.test.mjs

help:
	@echo "AGI Stack Unified Rust Workspace"
	@echo "  make build        - Build the Host, plugin worker, sidecars, web and desktop apps"
	@echo "  make build-operator - Build the Kubernetes agistack-operator binary"
	@echo "  make generate-crds  - Regenerate charts/agistack-operator/crds/*.yaml from Rust CRDs"
	@echo "  make dev          - Start agistack-host --profile cloud on :8000"
	@echo "  make dev DEV_MARKET_FAKE_DNS=1 - Trust synthetic DNS for the official market on loopback Cloud"
	@echo "  make dev-web      - Start Vite dev server on :3000 (proxying :8000)"
	@echo "  make dev-desktop  - Build Rust host + web bundle and launch Electron shell"
	@echo "  make cua-helper  - Build the background macOS Computer Use helper (macOS 14+)"
	@echo "  make test-cua-macos - Run isolated native, signed Desktop and Electron tests"
	@echo "  make test-cua-apps - Run real Chrome, Finder and TextEdit checks on temporary data"
	@echo "  make test-cua-deepseek - Run a paid DeepSeek Flash order in Electron and macOS apps"
	@echo "  make test-cua-vision - Run paid live Electron tests with ARK_API_KEY on synthetic tasks"
	@echo "  make plugin-local PLUGIN=<id|directory|all> - Sign and publish to this worktree's local market"
	@echo "  Add LOCAL_MARKET=1 to make dev or make dev-desktop to use isolated development profiles"
	@echo "  make plugin-seeds - Build signed default packages in isolated development profiles"
	@echo "  make headless     - Run a quick headless smoke turn"
	@echo "  make test         - Run all Rust tests (including ts-rs export) + Web tests"
	@echo "  make test-scripts-node - Run pure-Node script and governance unit tests without Cargo"
	@echo "  make test-k8s     - Validate operator CRD parity, Helm chart, examples, and helm lint/template matrix"
	@echo "  make test-desktop - Run Electron desktop shell and release script tests"
	@echo "  make test-plugin-cli - Build, sign and install external projects with the CLI"
	@echo "  make test-plugin-process-native - Swap signed debug and release programs on Unix"
	@echo "  make test-plugin-packages - Exercise signed packages in disposable profiles"
	@echo "  make test-plugin-clients - Verify the production SPA in Chrome and Electron"
	@echo "  make test-plugin-desktop-dual - Mount two signed UI and Wasm releases in Electron"
	@echo "  make test-plugin-desktop-public - Verify signed public upgrades and rollback in Electron"
	@echo "  make test-plugin-cloud-public - Verify signed public upgrades in Chrome with PostgreSQL and MinIO"
	@echo "  make test-plugin-standalone - Check standalone Wasm without native continuations"
	@echo "  make test-plugin-history - Verify signed historical GitHub releases and their UI"
	@echo "  make test-plugin-soak - Run repeated signed upgrades and rollbacks in Chrome"
	@echo "  make test-plugin-delivery - Run the standalone, CLI, package, native, client and soak tests"
	@echo "  make lint         - Run rustfmt --check, strict clippy -D warnings, TS typecheck, and arch guards"
	@echo "  make wasm         - Build the wasm32 core and run the SDK guest through Node and Wasmtime"
	@echo "  make export-ts    - Regenerate platform and plugin DTOs from Rust"
	@echo "  make check-export-ts - Check generated DTOs and repeatability without updating files"
	@echo "  make check-plugins - Check Rust and frontend package boundaries"
	@echo "  make check-arch   - Check workspace architectural invariants (LoC, purity, CSS tokens, zero-emoji)"
	@echo "  make bench        - Run real compiled latency and RSS benchmarks"
	@echo "  make ci           - Run full local CI gate"
	@echo "  make ci-plan      - Preview incremental CI impact plan against main"
	@echo "  make disk-usage   - Inspect workspace and target disk usage"

init:
	pnpm install

build: check-workspace
	cargo build $(HOST_PACKAGES) -p agistack-execd $(MCP_PACKAGES)
	pnpm --filter @agistack/web build
	pnpm --filter @agistack/desktop build

build-operator: check-workspace
	cargo build -p agistack-operator

generate-crds:
	cargo run -p agistack-operator -- crds --out-dir charts/agistack-operator/crds

# Keep this launcher opt-in out of MAKEFLAGS inherited by the Host's children.
dev: MAKEOVERRIDES := $(filter-out DEV_MARKET_FAKE_DNS=%,$(MAKEOVERRIDES))
dev:
ifeq ($(LOCAL_MARKET),1)
	cargo build --locked $(HOST_PACKAGES) $(MCP_PACKAGES)
	node scripts/dev-cloud.mjs --local-market $(DEV_HOST_ARGS)
else
	cargo build --locked $(HOST_PACKAGES)
	node scripts/dev-cloud.mjs $(DEV_HOST_ARGS)
endif

dev-web:
	pnpm --filter @agistack/web dev

ifeq ($(CUA),1)
dev-desktop: cua-helper
dev-desktop: export AGISTACK_CUA_HELPER_BIN := $(abspath $(or $(CARGO_TARGET_DIR),target)/debug/agistack-cua-helper)
endif

# Prefer the pair built below over an older release in Electron's search path.
dev-desktop: export AGISTACK_HOST_BIN ?= $(abspath $(or $(CARGO_TARGET_DIR),target)/debug/agistack-host$(if $(filter Windows_NT,$(OS)),.exe))
dev-desktop:
	cargo build --locked $(HOST_PACKAGES) $(MCP_PACKAGES)
	pnpm --filter @agistack/web build
ifeq ($(LOCAL_MARKET),1)
	node scripts/plugin-local.mjs desktop $(DEV_DESKTOP_ARGS)
else
	pnpm --filter @agistack/desktop start $(DEV_DESKTOP_ARGS)
endif

plugin-local:
	cargo build --locked $(HOST_PACKAGES) $(MCP_PACKAGES)
	node scripts/plugin-local.mjs publish

plugin-seeds:
	cargo build --locked $(HOST_PACKAGES) $(MCP_PACKAGES)
	node scripts/plugin-seeds.mjs

headless:
	cargo build --locked $(HOST_PACKAGES) $(MCP_PACKAGES)
	node scripts/headless.mjs

export-ts:
	node scripts/export-ts.mjs

check-export-ts:
	node scripts/export-ts.mjs --check

check-workspace:
	node scripts/plugin-workspace.mjs
	node scripts/check-toolchains.mjs

check-plugins: check-workspace
	node --test scripts/plugin-workspace.test.mjs
	pnpm --filter @agistack/web check:plugins

check-arch:
	node scripts/check-arch-constraints.mjs

ci-plan:
	node scripts/ci-impact.mjs --base main

test-scripts-node:
	node --test $(PURE_NODE_SCRIPT_TESTS)

test-rust: check-workspace check-export-ts
	node --test scripts/*.test.mjs tests/e2e/cua/window_filter.test.mjs
	cargo test --workspace --quiet

test-k8s:
	cargo test -p agistack-operator --test crd_parity
	node scripts/check-k8s-chart.mjs
	node --test scripts/check-k8s-chart.test.mjs

test-web:
	pnpm --filter @agistack/web test

test-desktop:
	pnpm --filter @agistack/desktop test && node --test scripts/desktop-update-manifest.test.mjs scripts/desktop-host-contracts.test.mjs scripts/desktop-stage-resources.test.mjs scripts/desktop-stage-resources-cli.test.mjs scripts/desktop-verify-os-signature.test.mjs scripts/desktop-mac-notarize-dmg.test.mjs

.PHONY: plugin-test-host plugin-test-web
plugin-test-host:
	cargo build --locked $(HOST_PACKAGES) $(MCP_PACKAGES)

plugin-test-web:
	pnpm --filter @agistack/web build

test-plugin-cli: plugin-test-host
	cargo test --locked -p agistack-host --test plugin_cli
	node --test tests/e2e/plugin_cli.mjs scripts/lib/plugin-local.test.mjs scripts/lib/plugin-programs.test.mjs

test-plugin-process-native: plugin-test-host
	cargo build --locked --release -p agistack-browser-mcp -p agistack-lsp-mcp
	AGISTACK_TEST_NATIVE_PROGRAM_DIR="$${CARGO_TARGET_DIR:-target}/release" node --test tests/e2e/plugin_process_upgrade.mjs

.PHONY: test-plugin-catalog test-plugin-tools test-plugin-sessions test-plugin-automation
.PHONY: test-plugin-tools-rust test-plugin-tools-e2e
test-plugin-packages: test-plugin-catalog test-plugin-tools test-plugin-sessions test-plugin-automation

test-plugin-catalog: plugin-test-host
	node --test --test-concurrency=2 tests/e2e/plugin_market.mjs tests/e2e/plugin_local_market.mjs tests/e2e/plugin_first_boot.mjs tests/e2e/plugin_profiles.mjs
	node --test --test-name-pattern=T2-CORE-07 tests/e2e/tiers/tier2_core_store.test.mjs
	node --test scripts/plugin-governance/policy-parity.test.mjs

test-plugin-tools: test-plugin-tools-rust test-plugin-tools-e2e

test-plugin-tools-rust:
	# Both guest builds run offline. The native host build omits wasm-only crates.
	cargo fetch --locked --target wasm32-unknown-unknown
	cargo test --locked -p agistack-plugins --test parallel_tools -- --ignored
	cargo test --locked -p agistack-host --bin agistack-host guest_idle_timeout_does_not_stall_a_second_call_or_fall_back -- --ignored

test-plugin-tools-e2e: plugin-test-host
	node --test --test-concurrency=2 tests/e2e/plugin_workspace.mjs tests/e2e/plugin_process_upgrade.mjs tests/e2e/plugin_mcp_upgrade.mjs tests/e2e/plugin_workspace_upgrade.mjs tests/e2e/plugin_bot_workspace.mjs

test-plugin-sessions: plugin-test-host
	node --test --test-concurrency=2 tests/e2e/plugin_stream_upgrade.mjs tests/e2e/plugin_plan_upgrade.mjs tests/e2e/plugin_workflow_upgrade.mjs tests/e2e/plugin_cloud_state.mjs tests/e2e/plugin_cloud_edge.mjs tests/e2e/plugin_memory_upgrade.mjs tests/e2e/plugin_deliverables.mjs

test-plugin-automation: plugin-test-host
	node --test --test-concurrency=2 tests/e2e/plugin_bot_upgrade.mjs tests/e2e/plugin_bot_autonomy.mjs tests/e2e/plugin_bot_agent_upgrade.mjs tests/e2e/plugin_bot_acp_upgrade.mjs tests/e2e/plugin_subagents.mjs tests/e2e/plugin_tasks.mjs tests/e2e/plugin_schedule_upgrade.mjs

test-plugin-clients: plugin-test-host plugin-test-web
	pnpm --filter @agistack/desktop build
	node --test --test-concurrency=1 apps/web/scripts/plugin-browser.mjs tests/e2e/plugin_ui_upgrade.mjs tests/e2e/plugin_local_market_ui.mjs tests/e2e/plugin_first_boot_ui.mjs tests/e2e/plugin_rightbar.mjs tests/e2e/plugin_parallel_ui.mjs tests/e2e/plugin_plan_upgrade_ui.mjs tests/e2e/plugin_stream_upgrade_ui.mjs tests/e2e/plugin_supervision_ui.mjs tests/e2e/plugin_workspace_upgrade_ui.mjs tests/e2e/plugin_records_upgrade_ui.mjs tests/e2e/plugin_bot_upgrade_ui.mjs tests/e2e/plugin_bot_desktop_upgrade.mjs tests/e2e/plugin_bot_task_center.mjs tests/e2e/plugin_desktop_lease_pressure.mjs tests/e2e/plugin_signed_ui.mjs tests/e2e/plugin_notifications.mjs

test-plugin-desktop-dual: plugin-test-host
	pnpm --filter @agistack/desktop build
	node --test tests/e2e/plugin_desktop_dual_mount.mjs

test-plugin-desktop-public: plugin-test-host
	pnpm --filter @agistack/desktop build
	AGISTACK_DESKTOP_PUBLIC=1 node --test tests/e2e/plugin_desktop_dual_mount.mjs

test-plugin-cloud-public: plugin-test-host
	node --test tests/e2e/plugin_cloud_dual_mount.mjs

test-plugin-standalone:
	@set -eu; deps="$$(cargo tree --locked -p agistack-host --no-default-features -e normal --prefix none)"; \
	if printf '%s\n' "$$deps" | grep -E '/plugins/[^/]+/backend\)'; then echo "Unexpected plugin backend in standalone Host"; exit 1; fi
	@set -eu; trap 'cargo build --locked $(HOST_PACKAGES)' EXIT; \
	cargo build --locked $(HOST_PACKAGES) --no-default-features; \
	AGISTACK_HOST_BIN="$${CARGO_TARGET_DIR:-target}/debug/agistack-host" node --test tests/e2e/plugin_standalone.mjs

test-plugin-history: plugin-test-host plugin-test-web
	node --test tests/e2e/plugin_history.mjs

test-plugin-soak: plugin-test-host plugin-test-web
	node --test tests/e2e/plugin_soak.mjs

# One prebuilt release for all signed package trials. Keep the standalone
# build separate, and run the browser benchmark after other clients exit.
test-plugin-delivery:
	$(MAKE) test-plugin-standalone
	$(MAKE) -j1 test-plugin-cli test-plugin-packages test-plugin-process-native test-plugin-clients test-plugin-desktop-dual test-plugin-soak

test-quickjs:
	pnpm --filter @agistack/plugin-sdk test:quickjs

test: test-rust test-web test-quickjs

wasm:
	cargo build -p agistack-plugin-host
	cargo build -p agistack-observability --features in-host
	cargo build -p agistack-core -p agistack-runtime -p agistack-plugin-abi -p agistack-skill-core --target wasm32-unknown-unknown
	cargo build -p agistack-plugin-sdk -p agistack-observability -p agistack-rightbar -p agistack-plugin-tools -p agistack-subagent-team-plugin -p agistack-deliverables -p agistack-plan-todo -p agistack-ptc-wasm-plugin -p agistack-cua-plugin -p agistack-cloud-edge -p agistack-cloud-sandbox -p agistack-memory-graph-plugin -p agistack-orchestration-plugin -p agistack-skills-rules-plugin -p agistack-workflows-plugin -p agistack-bot-agent-bridge -p agistack-bot -p agistack-bot-acp -p agistack-tools-workspace -p agistack-mcp-plugin -p agistack-dev-workspace -p agistack-llm-router -p agistack-agent-runtime --no-default-features --target wasm32-unknown-unknown
	node --test plugins/agistack.observability/tests/guest.mjs
	# Match the signed CLI payload for process activation. Keep the debug ABI test above.
	cargo build --locked -p agistack-observability -p agistack-rightbar --release --target wasm32-unknown-unknown --no-default-features
	AGISTACK_TEST_GUEST="$$(cd "$${CARGO_TARGET_DIR:-target}" && pwd)/wasm32-unknown-unknown/release/agistack_observability.wasm" \
	AGISTACK_TEST_RIGHTBAR="$$(cd "$${CARGO_TARGET_DIR:-target}" && pwd)/wasm32-unknown-unknown/release/agistack_rightbar.wasm" \
	cargo test -p agistack-plugins --test wasm_module_guest -- --ignored
	AGISTACK_TEST_RECORDS="$$(cd "$${CARGO_TARGET_DIR:-target}" && pwd)/wasm32-unknown-unknown/debug/agistack_deliverables.wasm" cargo test -p agistack-plugins --test parallel_records -- --ignored

fmt:
	cargo fmt --all

lint:
	cargo fmt --all -- --check
	cargo clippy --workspace --all-targets -- -D warnings
	pnpm -r typecheck
	node scripts/check-toolchains.mjs
	$(MAKE) check-arch

bench:
	cargo build -p agistack-plugin-host --release
	cargo build -p agistack-bench-guest -p agistack-observability --release --target wasm32-unknown-unknown --no-default-features
	AGISTACK_TEST_GUEST="$$(cd "$${CARGO_TARGET_DIR:-target}" && pwd)/wasm32-unknown-unknown/release/agistack_observability.wasm" \
	AGISTACK_BENCH_GUEST="$$(cd "$${CARGO_TARGET_DIR:-target}" && pwd)/wasm32-unknown-unknown/release/agistack_bench_guest.wasm" \
	cargo test -p agistack-bench --release -- --include-ignored --nocapture

.PHONY: ci-web-bundle
# Both CI entry points run the workspace typecheck before bundling.
ci-web-bundle: SHELL := /bin/bash
ci-web-bundle:
	pnpm --filter @agistack/web exec vite build
	@set -eo pipefail; \
	total_gz=$$(gzip -c apps/web/dist/assets/*.js | wc -c); \
	echo "Total gzipped JS bytes: $$total_gz"; \
	test "$$total_gz" -lt 512000

ci: lint wasm test test-k8s bench
	$(MAKE) ci-web-bundle

disk-usage:
	df -h .
	du -sh target node_modules crates apps 2>/dev/null || true

clean:
	rm -rf apps/web/dist apps/desktop/dist .agistack-data

.PHONY: cua-helper test-cua-macos test-cua-vision test-cua-apps test-cua-deepseek
cua-helper:
	@mkdir -p "$${CARGO_TARGET_DIR:-target}/debug"
	xcrun swiftc -target "$$(uname -m)-apple-macos14.0" -O -warnings-as-errors apps/cua-helper/macos/*.swift -o "$${CARGO_TARGET_DIR:-target}/debug/agistack-cua-helper"

test-cua-macos test-cua-vision test-cua-apps test-cua-deepseek: export AGISTACK_CUA_TEST_HELPER := $(abspath $(or $(CARGO_TARGET_DIR),target)/debug/agistack-cua-helper)
test-cua-macos test-cua-vision test-cua-apps test-cua-deepseek: export AGISTACK_HOST_BIN := $(abspath $(or $(CARGO_TARGET_DIR),target)/debug/agistack-host)
test-cua-macos test-cua-apps: export AGISTACK_CUA_MCP_BIN := $(abspath $(or $(CARGO_TARGET_DIR),target)/debug/agistack-cua-mcp)
test-cua-macos: cua-helper check-workspace
	cargo build --locked $(HOST_PACKAGES) -p agistack-cua-mcp
	cargo test --locked -p agistack-adapters-cua -p agistack-cua-mcp -p agistack-cua-plugin -p agistack-cua-contracts -- --include-ignored
	cargo test --locked -p agistack-host --test cua_tool_effects
	pnpm --filter @agistack/cua-ui test
	pnpm --filter @agistack/web build
	pnpm --filter @agistack/desktop build
	node --test --test-concurrency=1 tests/e2e/cua/native.mjs tests/e2e/cua/vision_fixture.mjs tests/e2e/cua/ui.mjs

test-cua-vision: cua-helper check-workspace
	@test -n "$$ARK_API_KEY" || { echo "Set ARK_API_KEY to enable billed vision calls"; exit 1; }
	cargo build --locked $(HOST_PACKAGES)
	pnpm --filter @agistack/web build
	pnpm --filter @agistack/desktop build
	AGISTACK_CUA_LIVE=1 node --test tests/e2e/cua/live.mjs

test-cua-apps: cua-helper check-workspace
	cargo build --locked -p agistack-cua-mcp
	node --test --test-concurrency=1 tests/e2e/cua/window_filter.test.mjs tests/e2e/cua/order_browser.test.mjs tests/e2e/cua/finder.test.mjs tests/e2e/cua/textedit.mjs

test-cua-deepseek: cua-helper check-workspace
	@test -n "$$DEEPSEEK_API_KEY" || { echo "Set DEEPSEEK_API_KEY to enable billed vision calls"; exit 1; }
	cargo build --locked $(HOST_PACKAGES)
	pnpm --filter @agistack/web build
	pnpm --filter @agistack/desktop build
	AGISTACK_CUA_DEEPSEEK=1 node --test tests/e2e/cua/cross_app.mjs
