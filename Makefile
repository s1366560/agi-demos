# =============================================================================
# MemStack - Enterprise AI Memory Cloud Platform
# =============================================================================
# A comprehensive Makefile for managing the MemStack project including
# backend services, web frontend, SDK, testing, and development tools.
#
# Quick Start:
#   make init     - First time setup (install + start infra)
#   make dev      - Start development services
#   make reset    - Complete reset (stop + clean + reinit)
#   make fresh    - Fresh start from zero (reset + init + dev)
#
# Project Structure:
#   - src/          : Hexagonal architecture backend (Python)
#   - src/tests/    : Unit, integration, contract & performance tests
#   - web/          : React frontend (TypeScript/Vite)
#   - sdk/python/   : Python SDK
# =============================================================================

.PHONY: help install update clean init reset fresh restart restart-full stop logs status doctor
.PHONY: disk-usage clean-cache clean-build-cache clean-backend clean-web clean-docker clean-logs
.PHONY: dev dev-all dev-prepare dev-app-start dev-stop dev-app-stop dev-infra-base dev-infra-dev dev-infra dev-compute dev-backend dev-web dev-web-stop plugin-bundle-upgrade
.PHONY: workspace-core-build workspace-core-configure workspace-core-start workspace-core-health workspace-core-status workspace-core-logs workspace-core-stop
.PHONY: obs-start obs-stop obs-status obs-logs obs-ui
.PHONY: drone-up drone-down drone-logs
.PHONY: reranker-build reranker-up reranker-down reranker-restart reranker-logs reranker-status reranker-test
.PHONY: sandbox-build sandbox-run sandbox-stop sandbox-restart sandbox-status sandbox-logs sandbox-shell sandbox-clean sandbox-reset sandbox-test
.PHONY: ray-up ray-up-dev ray-down ray-reload agent-actor-up
.PHONY: plugin-build-all plugin-v2-contract-gate plugin-docs plugin-docs-check
.PHONY: desktop desktop-bundle desktop-bundle-smoke desktop-electron-frontend run-desktop run-desktop-electron
.PHONY: helm-build-images helm-lint helm-package helm-install-dev helm-test-dev helm-verify-dev helm-uninstall-dev

# =============================================================================
# Default Target
# =============================================================================

COMPOSE_BASE ?= docker-compose.yml
COMPOSE_RAY ?= docker-compose.ray.yml
COMPOSE_RAY_DEV ?= docker-compose.ray.override.yml
COMPOSE_ACTOR ?= docker-compose.agent-actor.yml
COMPOSE_OBS ?= docker-compose.observability.yml
COMPOSE_RERANKER ?= docker-compose.reranker.yml
COMPOSE_CMD ?= docker compose -f $(COMPOSE_BASE)
COMPOSE_ALL ?= docker compose -f $(COMPOSE_BASE) -f $(COMPOSE_RAY) -f $(COMPOSE_ACTOR)
COMPOSE_DEV ?= docker compose -f $(COMPOSE_BASE) -f $(COMPOSE_RAY) -f $(COMPOSE_RAY_DEV) -f $(COMPOSE_ACTOR)
COMPOSE_RAY_DEV_CMD ?= docker compose -f $(COMPOSE_BASE) -f $(COMPOSE_RAY) -f $(COMPOSE_RAY_DEV)
COMPOSE_DRONE ?= docker compose -f $(COMPOSE_BASE) -f config/drone/docker-compose.yml
COMPOSE_RERANKER_CMD ?= COMPOSE_IGNORE_ORPHANS=True docker compose -f $(COMPOSE_RERANKER)
OBS_SHARED_SERVICES ?= postgres redis minio minio-setup
OBS_STACK_SERVICES ?= langfuse-db-init langfuse-storage-setup langfuse-clickhouse langfuse-web langfuse-worker prometheus grafana otel-collector jaeger
HELM_CHART ?= charts/memstack
HELM_RELEASE ?= memstack
HELM_NAMESPACE ?= memstack
HELM_TIMEOUT ?= 15m
HELM_PACKAGE_DIR ?= dist/helm
RERANKER_PORT ?= 8081
RERANKER_URL ?= http://localhost:$(RERANKER_PORT)
RERANKER_LOG ?= logs/reranker.log
RERANKER_PID ?= logs/reranker.pid
RERANKER_TMUX_SESSION ?= memstack-reranker-dev
RERANK_MODEL_ID ?= BAAI/bge-reranker-base
RERANK_BATCH_SIZE ?= 8
RERANK_MAX_LENGTH ?= 512
RERANK_HOST ?= 0.0.0.0
RERANKER_LOG_LEVEL ?= info
RERANKER_SHELL_CMD ?= sh docker/reranker/run-shell.sh
WORKSPACE_CORE_PORT ?= 4319
WORKSPACE_CORE_SERVICE ?= memstack-workspace-core
DEV_STARTUP_TIMEOUT ?= 60
DEV_STOP_TIMEOUT ?= 10
DEV_PYTHON ?= .venv/bin/python
DEV_SERVICES_CMD ?= $(DEV_PYTHON) scripts/dev/services.py
DEV_COMPOSE_WAIT_CMD ?= $(DEV_PYTHON) scripts/dev/wait_compose.py
DEV_BUILD_CMD ?= $(DEV_PYTHON) scripts/dev/build_compose.py
AGISTACK_DIR ?= agi-stack
PNPM ?= corepack pnpm
MEMSTACK_DEV_ROOT := $(CURDIR)
include $(dir $(lastword $(MAKEFILE_LIST)))scripts/dev/profile.mk
WEB_DEV_CMD ?= node_modules/.bin/vite --config vite.config.ts $(if $(filter full,$(MEMSTACK_DEV_PROFILE)),--mode full) --host 0.0.0.0 --port 3000
STANDARD_DEV = STANDARD_DIRECTORY="$(STANDARD_DIRECTORY)" uv run --locked python -m scripts.dev.standard_project


help: ## Show this help message
	@echo "MemStack Development Commands"
	@echo "============================="
	@echo ""
	@echo " Quick Start:"
	@echo "  init      - First time setup (install + infra)"
	@echo "  dev       - Start all services (API + workers + web)"
	@echo "  stop      - Stop all services"
	@echo "  status    - Show service status"
	@echo "  doctor    - Report managed process, port, and Compose health"
	@echo "  restart   - Restart managed API/Web only"
	@echo "  restart-full - Force all development processes to restart"
	@echo ""
	@echo " Development:"
	@echo "  dev-backend    - Start API server (foreground)"
	@echo "  dev-web        - Start web frontend (foreground)"
	@echo "  infra          - Start infrastructure only"
	@echo "  logs           - View all service logs"
	@echo "  drone-up       - Start optional Drone CI services"
	@echo "  reranker-up    - Start local reranker API"
	@echo "  workspace-core-start - Start the Avernet Workspace authority"
	@echo ""
	@echo " Ray Actors:"
	@echo "  ray-up         - Start Ray cluster (production)"
	@echo "  ray-up-dev     - Start Ray cluster (development with hot reload)"
	@echo "  ray-down       - Stop Ray cluster"
	@echo "  ray-reload     - Reload Ray services after code changes"
	@echo "  ray-rebuild    - Rebuild Ray images"
	@echo "  agent-actor-up - Start agent actor worker"
	@echo ""
	@echo " Testing & Quality:"
	@echo "  test      - Run all tests"
	@echo "  lint      - Lint all code"
	@echo "  format    - Format all code"
	@echo "  check     - Run format + lint + test"
	@echo "  desktop   - Build installable desktop client"
	@echo "  guard-refresh-select - Check wrapped execute(select(...)) usage"
	@echo "  plugin-build-all - Validate protocol-v2 plugin artifacts"
	@echo "  plugin-v2-contract-gate - Verify generated V2 catalogs and contract completeness"
	@echo "  plugin-docs       - Generate developer-facing plugin catalog docs"
	@echo "  plugin-docs-check - Verify generated plugin docs are current"
	@echo "  plugin-bundle-upgrade - Sync ROOT builtin bundle reference (runs during dev)"
	@echo ""
	@echo " Disk maintenance:"
	@echo "  disk-usage        - Preview known build caches"
	@echo "  clean-cache       - Reclaim idle incremental caches"
	@echo "  clean-build-cache - Reclaim idle Rust build caches (rebuild required)"
	@echo ""
	@echo " Database:"
	@echo "  db-init   - Initialize database"
	@echo "  db-reset  - Reset database (WARNING: deletes data)"
	@echo "  db-shell  - Open PostgreSQL shell"
	@echo ""
	@echo " Sandbox:"
	@echo "  sandbox-build   - Build sandbox image"
	@echo "  sandbox-run     - Start sandbox (VNC=x11vnc for fallback)"
	@echo "  sandbox-stop    - Stop sandbox"
	@echo "  sandbox-status  - Show sandbox status"
	@echo "  sandbox-shell   - Open sandbox shell"
	@echo ""
	@echo "Use 'make help-full' for all commands"

help-full: ## Show all available commands
	@echo "MemStack - All Commands"
	@echo "======================="
	@echo ""
	@echo " Quick Start:"
	@echo "  init             - First time setup (install + infra)"
	@echo "  dev              - Start all services (API + workers + web)"
	@echo "  stop             - Stop all services (alias: dev-stop)"
	@echo "  status           - Show service status"
	@echo "  restart          - Restart managed API/Web only"
	@echo "  reset            - Complete reset (stop + clean)"
	@echo "  fresh            - Fresh start (reset + init + dev)"
	@echo ""
	@echo " Setup & Installation:"
	@echo "  install          - Install all dependencies"
	@echo "  install-backend  - Install backend dependencies"
	@echo "  install-web      - Install web dependencies"
	@echo "  update           - Update all dependencies"
	@echo ""
	@echo " Development:"
	@echo "  dev-backend      - Start API server (foreground)"
	@echo "  dev-web          - Start web frontend (foreground)"
	@echo "  infra            - Start infrastructure (alias: dev-infra)"
	@echo "  logs             - View all logs (alias: dev-logs)"
	@echo "  workspace-core-build  - Build the Avernet Workspace authority image"
	@echo "  workspace-core-start  - Start and health-check the Workspace authority"
	@echo "  workspace-core-status - Show Workspace Core container health"
	@echo "  workspace-core-logs   - Follow Workspace Core logs"
	@echo "  workspace-core-stop   - Stop Workspace Core without deleting data"
	@echo "  plugin-bundle-upgrade - Sync ROOT builtin bundle reference to the current production digest"
	@echo ""
	@echo " Ray Actors:"
	@echo "  ray-up           - Start Ray cluster (production)"
	@echo "  ray-up-dev       - Start Ray cluster (development with hot reload)"
	@echo "  ray-down         - Stop Ray cluster"
	@echo "  ray-reload       - Reload Ray services after code changes"
	@echo "  ray-rebuild      - Rebuild Ray images"
	@echo "  agent-actor-up   - Start agent actor worker"
	@echo ""
	@echo " Testing:"
	@echo "  test             - Run all tests"
	@echo "  test-unit        - Unit tests only"
	@echo "  test-integration - Integration tests only"
	@echo "  test-backend     - Backend tests"
	@echo "  test-web         - Web tests"
	@echo "  test-e2e         - End-to-end tests"
	@echo "  test-coverage    - Tests with coverage"
	@echo "  plugin-build-all - Validate protocol-v2 plugin artifacts"
	@echo "  plugin-v2-contract-gate - Verify generated V2 catalogs and contract completeness"
	@echo "  plugin-docs       - Generate developer-facing plugin catalog docs"
	@echo "  plugin-docs-check - Verify generated plugin docs are current"
	@echo ""
	@echo " Code Quality:"
	@echo "  format           - Format all code"
	@echo "  format-backend   - Format Python"
	@echo "  format-web       - Format TypeScript"
	@echo "  lint             - Lint all code"
	@echo "  lint-backend     - Lint Python"
	@echo "  lint-web         - Lint TypeScript"
	@echo "  guard-refresh-select - Check wrapped execute(select(...)) usage"
	@echo "  check            - Run format + lint + test"
	@echo ""
	@echo " Database:"
	@echo "  db-init          - Initialize database"
	@echo "  db-reset         - Reset database"
	@echo "  db-shell         - PostgreSQL shell"
	@echo "  db-migrate       - Run migrations"
	@echo "  db-status        - Migration status"
	@echo ""
	@echo " Docker:"
	@echo "  docker-up        - Start Docker services"
	@echo "  docker-down      - Stop Docker services"
	@echo "  docker-logs      - Show Docker logs"
	@echo "  docker-clean     - Clean containers/volumes"
	@echo "  reranker-up      - Start local reranker API"
	@echo "  reranker-test    - Smoke-test local reranker API"
	@echo "  ray-up           - Start Ray cluster"
	@echo "  ray-down         - Stop Ray cluster"
	@echo "  agent-actor-up   - Start Ray agent actor worker"
	@echo ""
	@echo " Observability:"
	@echo "  obs-start        - Start observability stack"
	@echo "  obs-stop         - Stop observability"
	@echo "  obs-status       - Show observability status"
	@echo "  obs-ui           - Show UI URLs"
	@echo ""
	@echo " Drone CI/CD:"
	@echo "  drone-up         - Start optional Drone server + Docker runner"
	@echo "  drone-down       - Stop optional Drone services"
	@echo "  drone-logs       - Follow Drone service logs"
	@echo ""
	@echo " Sandbox:"
	@echo "  sandbox-build    - Build sandbox image"
	@echo "  sandbox-run      - Start sandbox (VNC=x11vnc|tigervnc)"
	@echo "  sandbox-stop     - Stop sandbox"
	@echo "  sandbox-restart  - Restart sandbox"
	@echo "  sandbox-status   - Show status & processes"
	@echo "  sandbox-logs     - Show sandbox logs"
	@echo "  sandbox-shell    - Open shell (ROOT=1 for root)"
	@echo "  sandbox-clean    - Remove container/volume"
	@echo "  sandbox-reset    - Clean and rebuild"
	@echo "  sandbox-test     - Run validation tests"
	@echo ""
	@echo " Production:"
	@echo "  build            - Build all for production"
	@echo "  desktop          - Build installable desktop client"
	@echo "  desktop-bundle   - Build desktop client bundle"
	@echo "  serve            - Start production server"
	@echo "  helm-verify-dev  - Build images, package chart, install, and run Helm tests"
	@echo ""
	@echo " Utilities:"
	@echo "  clean            - Remove generated files"
	@echo "  shell            - Python shell"
	@echo "  get-api-key      - Show API key info"
	@echo "  hooks-install    - Install git hooks"

# =============================================================================
# Quick Start Commands (Environment Reset & Initialization)
# =============================================================================

ifeq ($(MEMSTACK_DEV_PROFILE),standard)
init:
	@$(STANDARD_DEV) init
dev:
	@$(STANDARD_DEV) start
restart restart-full:
	@$(STANDARD_DEV) restart
stop dev-stop:
	@$(STANDARD_DEV) stop
logs dev-logs:
	@$(STANDARD_DEV) logs
reset:
	@$(STANDARD_DEV) reset
status:
	@$(STANDARD_DEV) status
else
init: init-full
dev: dev-all
restart: restart-full-apps
restart-full: restart-full-stack
stop: dev-stop
logs: dev-logs
status: status-full
reset: reset-full
endif

init-full: ## Prepare a full-stack development checkout
	@echo " Initializing MemStack development environment..."
	@echo ""
	@if [ ! -f .env ]; then \
		echo "Step 0: Creating .env from .env.example..."; \
		cp .env.example .env; \
		echo " .env created (edit to customize passwords/API keys)"; \
		echo ""; \
	fi
	@echo "Step 1/2: Installing dependencies..."
	@$(MAKE) install
	@echo ""
	@echo "Step 2/2: Starting infrastructure services..."
	@$(MAKE) dev-infra
	@$(MAKE) db-wait
	@echo ""
	@echo " Environment initialized!"
	@echo ""
	@echo " Default credentials (auto-created on first 'make dev'):"
	@echo "   Admin: admin@memstack.ai / adminpassword"
	@echo "   User:  user@memstack.ai  / userpassword"
	@echo ""
	@echo " Start development with: make dev"

reset-full: ## Complete reset: stop services, clean everything, prepare for reinit
	@echo " Resetting MemStack environment..."
	@echo ""
	@echo "Step 1/3: Stopping all services..."
	@$(MAKE) dev-stop 2>/dev/null || true
	@echo ""
	@echo "Step 2/3: Cleaning Docker volumes and containers..."
	@docker compose down -v --remove-orphans 2>/dev/null || true
	@echo ""
	@echo "Step 3/3: Cleaning build artifacts and logs..."
	@$(MAKE) clean-backend
	@$(MAKE) clean-logs
	@echo ""
	@echo " Environment reset complete!"
	@echo ""
	@echo " Reinitialize with: make init"
	@echo " Or start fresh with: make fresh"

fresh: reset init dev ## Fresh start: reset everything and start development
	@echo ""
	@echo " Fresh environment ready!"

restart-full-apps: ## Restart only this checkout's managed API/Web processes
	@$(MAKE) dev-app-stop
	@$(MAKE) dev-app-start
	@echo " Services restarted"

restart-full-stack: ## Force a full development process restart, retaining database volumes
	@$(MAKE) stop
	@$(MAKE) dev

# Convenience aliases
infra: dev-infra ## Start infrastructure (alias for dev-infra)

reset-db: ## Reset only the database (keep Docker volumes)
	@echo "  Resetting database only..."
	@docker compose exec -T postgres psql -U postgres -c "DROP DATABASE IF EXISTS memstack;" 2>/dev/null || true
	@docker compose exec -T postgres psql -U postgres -c "CREATE DATABASE memstack;" 2>/dev/null || true
	@$(MAKE) db-schema
	@echo " Database reset complete (default data will be created on next 'make dev')"

reset-hard: ## Hard reset: remove all Docker data including images
	@echo "  WARNING: This will remove ALL Docker data including images!"
	@read -p "Are you sure? [y/N] " -n 1 -r; \
	echo; \
	if [[ $$REPLY =~ ^[Yy]$$ ]]; then \
		$(MAKE) dev-stop 2>/dev/null || true; \
		docker compose down -v --remove-orphans --rmi local 2>/dev/null || true; \
		$(MAKE) clean; \
		echo " Hard reset complete"; \
		echo ""; \
		echo " Reinitialize with: make init"; \
	else \
		echo " Aborted"; \
	fi

# =============================================================================
# Setup & Installation
# =============================================================================

install: install-backend install-web ## Install all dependencies
	@echo " All dependencies installed"

install-backend: ## Install backend Python dependencies
	@echo " Installing backend dependencies..."
	uv sync --extra dev --extra neo4j --extra evaluation
	@echo " Backend dependencies installed"

install-web: ## Install web frontend dependencies
	@echo " Installing web dependencies..."
	cd web && $(PNPM) install --frozen-lockfile
	@echo " Web dependencies installed"

update: ## Update all dependencies
	@echo " Updating dependencies..."
	uv lock --upgrade
	cd web && $(PNPM) update
	@echo " Dependencies updated"

# =============================================================================
# Development
# =============================================================================


dev-prepare: dev-infra-base ## Migrate, sync bundles, and reconcile images before touching API/Web
	@$(MAKE) db-init
	@$(MAKE) db-schema
	@$(MAKE) plugin-bundle-upgrade
	@$(MAKE) -j2 dev-compute workspace-core-start

dev-app-start: ## Start this checkout's managed API and Web after preparation has succeeded
	@$(DEV_SERVICES_CMD) start --repo "$(CURDIR)" --timeout $(DEV_STARTUP_TIMEOUT) --web-command '$(subst ','"'"',$(WEB_DEV_CMD))'

dev-all: dev-prepare
	@$(MAKE) dev-app-start
	@echo " Development services ready: API http://localhost:8000 · Web http://localhost:3000"

dev-app-stop: ## Stop only this checkout's managed API and Web processes
	@$(DEV_SERVICES_CMD) stop --repo "$(CURDIR)" --timeout $(DEV_STOP_TIMEOUT)

ifeq ($(MEMSTACK_DEV_PROFILE),full)
dev-stop: dev-app-stop ## Stop managed development services without deleting infrastructure data
	@$(COMPOSE_DEV) stop --timeout $(DEV_STOP_TIMEOUT) agent-actor-worker ray-worker ray-head $(WORKSPACE_CORE_SERVICE)
	@echo " Development services stopped"

dev-logs: ## Show all service logs (follow mode)
	@echo " Showing logs (Ctrl+C to exit)..."
	@tail -f logs/api.log logs/web.log

endif

dev-backend: ## Start backend development server  (API only, foreground)
	@echo " Starting backend API server..."
	env RAY_ADDRESS=ray://localhost:10001 RAY_NAMESPACE=memstack uv run uvicorn src.infrastructure.adapters.primary.web.main:app --host 0.0.0.0 --port 8000

dev-web: ## Start web development server
	@echo " Starting web development server..."
	@if lsof -i :3000 2>/dev/null | grep -q LISTEN; then \
		echo " Port 3000 is already in use. Stop existing process first with: make dev-web-stop"; \
		exit 1; \
	fi
	cd web && $(WEB_DEV_CMD)

dev-web-stop: ## Stop this checkout's managed Web frontend
	@$(DEV_SERVICES_CMD) stop --repo "$(CURDIR)" --service web --timeout $(DEV_STOP_TIMEOUT)

dev-infra: ## Start infrastructure services only (production mode)
	@echo " Starting infrastructure services (production mode)..."
	@$(DEV_BUILD_CMD) --repo "$(CURDIR)" --service ray-head -- $(COMPOSE_ALL)
	@$(COMPOSE_ALL) up -d --no-build neo4j postgres redis minio minio-setup ray-head ray-worker agent-actor-worker
	@echo " Infrastructure services started"
	@echo "   Neo4j: http://localhost:7474"
	@echo "   Postgres: localhost:5432"
	@echo "   Redis: localhost:6379"
	@echo "   MinIO: http://localhost:9000 (console: http://localhost:9001)"
	@echo "   Ray Dashboard: http://localhost:8265"
	@echo ""
	@echo " Start observability stack with: make obs-start"
	@echo " Note: For development with hot reload, use: make dev-infra-dev"

dev-infra-base: ## Start shared infrastructure and complete object-storage initialization
	@$(COMPOSE_DEV) up -d --wait --wait-timeout $(DEV_STARTUP_TIMEOUT) neo4j postgres redis minio
	@$(COMPOSE_DEV) up -d --no-deps minio-setup
	@$(DEV_COMPOSE_WAIT_CMD) --timeout $(DEV_STARTUP_TIMEOUT) --state completed --service minio-setup -- $(COMPOSE_DEV)

dev-compute: ## Start one consistent development Ray/actor configuration
	@$(DEV_BUILD_CMD) --repo "$(CURDIR)" --service ray-head -- $(COMPOSE_DEV)
	@$(COMPOSE_DEV) up -d --no-build --wait --wait-timeout $(DEV_STARTUP_TIMEOUT) ray-head ray-worker agent-actor-worker

dev-infra-dev: dev-infra-base ## Start infrastructure with locked dependencies and live source mounts
	@$(MAKE) dev-compute

plugin-bundle-upgrade: ## Sync initialized scopes to the current builtin bundle, preserving customizations
	@echo " Syncing initialized builtin plugin bundle references..."
	@uv run python scripts/upgrade_root_builtin_bundle_v2.py --all-initialized-scopes --auto --actor-id make:plugin-bundle-upgrade

workspace-core-build: ## Build the independent Avernet Workspace Core image
	@echo " Building Avernet Workspace Core..."
	@$(DEV_BUILD_CMD) --repo "$(CURDIR)" --service $(WORKSPACE_CORE_SERVICE) -- $(COMPOSE_CMD)

workspace-core-configure: ## Fill missing private local Workspace Core settings
	@uv run python scripts/workspace-core/bootstrap-local-env.py --env-file .env

workspace-core-start: workspace-core-configure ## Build, start and health-check Avernet Workspace Core
	@echo " Starting Avernet Workspace Core..."
	@$(DEV_BUILD_CMD) --repo "$(CURDIR)" --service $(WORKSPACE_CORE_SERVICE) -- $(COMPOSE_CMD)
	@$(COMPOSE_CMD) up -d --no-build $(WORKSPACE_CORE_SERVICE)
	@$(MAKE) workspace-core-health

workspace-core-health: ## Wait for Avernet Workspace Core to become healthy
	@echo " Waiting for Avernet Workspace Core health..."
	@$(DEV_COMPOSE_WAIT_CMD) --timeout $(DEV_STARTUP_TIMEOUT) --state healthy --service $(WORKSPACE_CORE_SERVICE) -- $(COMPOSE_CMD)
	@echo " Avernet Workspace Core is healthy at http://127.0.0.1:$(WORKSPACE_CORE_PORT)"

workspace-core-status: ## Show Avernet Workspace Core container and health status
	@$(COMPOSE_CMD) ps $(WORKSPACE_CORE_SERVICE)

workspace-core-logs: ## Follow Avernet Workspace Core logs
	@$(COMPOSE_CMD) logs -f $(WORKSPACE_CORE_SERVICE)

workspace-core-stop: ## Stop Avernet Workspace Core without deleting its data volume
	@$(COMPOSE_CMD) stop $(WORKSPACE_CORE_SERVICE)

doctor: ## Report this checkout's managed services without starting, stopping, or deleting anything
	@echo " Development doctor"
	@echo "==================="
	@status=0; $(DEV_SERVICES_CMD) status --repo "$(CURDIR)" --timeout $(DEV_STARTUP_TIMEOUT) || status=$$?; \
		$(COMPOSE_DEV) ps; \
		$(COMPOSE_CMD) ps $(WORKSPACE_CORE_SERVICE); \
		exit $$status

status-full: ## Show status of full-stack services
	@echo " Service Status"
	@echo "================"
	@echo ""
	@echo "Docker Services:"
	@$(COMPOSE_CMD) ps 2>/dev/null || echo "  Docker not running"
	@$(COMPOSE_CMD) ps $(WORKSPACE_CORE_SERVICE) 2>/dev/null || echo "  Workspace Core: Not running"
	@echo ""
	@echo "Background Processes:"
	@$(DEV_SERVICES_CMD) status --repo "$(CURDIR)" --timeout $(DEV_STARTUP_TIMEOUT)
	@echo ""
	@echo "Ports:"
	@lsof -i :8000 2>/dev/null | grep -q LISTEN && echo "  8000 (API):  In use" || echo "  8000 (API):  Free"
	@lsof -i :$(WORKSPACE_CORE_PORT) 2>/dev/null | grep -q LISTEN && echo "  $(WORKSPACE_CORE_PORT) (Workspace Core):  In use" || echo "  $(WORKSPACE_CORE_PORT) (Workspace Core):  Free"
	@lsof -i :3000 2>/dev/null | grep -q LISTEN && echo "  3000 (Web):  In use" || echo "  3000 (Web):  Free"
	@lsof -i :5432 2>/dev/null | grep -q LISTEN && echo "  5432 (Postgres):  In use" || echo "  5432 (Postgres):  Free"
	@lsof -i :7687 2>/dev/null | grep -q LISTEN && echo "  7687 (Neo4j):  In use" || echo "  7687 (Neo4j):  Free"
	@lsof -i :6379 2>/dev/null | grep -q LISTEN && echo "  6379 (Redis):  In use" || echo "  6379 (Redis):  Free"
	@lsof -i :9000 2>/dev/null | grep -q LISTEN && echo "  9000 (MinIO):  In use" || echo "  9000 (MinIO):  Free"
	@lsof -i :8265 2>/dev/null | grep -q LISTEN && echo "  8265 (Ray Dashboard):  In use" || echo "  8265 (Ray Dashboard):  Free"
	@lsof -i :10001 2>/dev/null | grep -q LISTEN && echo "  10001 (Ray Client):  In use" || echo "  10001 (Ray Client):  Free"
	@lsof -i :16686 2>/dev/null | grep -q LISTEN && echo "  16686 (Jaeger):  In use" || echo "  16686 (Jaeger):  Free"
	@lsof -i :9090 2>/dev/null | grep -q LISTEN && echo "  9090 (Prometheus):  In use" || echo "  9090 (Prometheus):  Free"
	@lsof -i :6080 2>/dev/null | grep -q LISTEN && echo "  6080 (Desktop):  In use" || echo "  6080 (Desktop):  Free"
	@lsof -i :7681 2>/dev/null | grep -q LISTEN && echo "  7681 (Terminal):  In use" || echo "  7681 (Terminal):  Free"
	@lsof -i :$(RERANKER_PORT) 2>/dev/null | grep -q LISTEN && echo "  $(RERANKER_PORT) (Reranker):  In use" || echo "  $(RERANKER_PORT) (Reranker):  Free"

# =============================================================================
# Testing
# =============================================================================

test: test-backend test-web ## Run all tests
	@echo " All tests completed"

test-backend: ## Run backend tests
	@echo " Running backend tests..."
	uv run pytest -v --tb=short

test-unit: ## Run unit tests only
	@echo " Running unit tests..."
	uv run pytest -m "not integration and not performance" -v --tb=short

test-integration: ## Run integration tests only
	@echo " Running integration tests..."
	uv run pytest -m "integration" -v --tb=short

test-performance: ## Run performance tests only (requires perf infra)
	@echo " Running performance tests..."
	uv run pytest -m "performance" -v --tb=short

test-web: ## Run web tests
	@echo " Running web tests..."
	cd web && $(PNPM) run test

test-e2e: ## Run end-to-end tests (requires services running)
	@echo " Running E2E tests..."
	cd web && $(PNPM) run test:e2e

test-snapshot: ## Run zero-key Rust + Signed UI recorded session snapshot gates
	@echo " Running zero-key recorded session & cross-language UI snapshot gates..."
	cd agi-stack && CARGO_INCREMENTAL=0 cargo test -p agistack-core --test recorded_session_snapshots -q
	node --test plugins/business/agent/ui/signed/tests/projections_and_cards.test.mjs plugins/business/agent/ui/signed/tests/snapshot_gate.test.mjs
	python3 scripts/generate_typed_page_rpc.py --check
	uv run python scripts/generate_architecture_catalogs.py --check

test-coverage: ## Run tests with coverage report
	@echo " Running tests with coverage..."
	uv run pytest --cov=src --cov=plugins/business --cov=plugins/adapters --cov-report=html --cov-report=term-missing --cov-fail-under=80
	@echo " Coverage report generated: htmlcov/index.html"

test-watch: ## Run tests in watch mode
	@echo " Running tests in watch mode..."
	uv run pytest -f

# =============================================================================
# Code Quality
# =============================================================================

format: format-backend format-web ## Format all code
	@echo " All code formatted"

format-backend: ## Format Python code
	@echo " Formatting Python code..."
	uv run ruff check --fix src/ sdk/ plugins/business plugins/adapters
	uv run ruff format src/ sdk/ plugins/business plugins/adapters
	@echo " Python code formatted"

format-web: ## Format TypeScript code
	@echo " Formatting TypeScript code..."
	cd web && $(PNPM) run lint --fix
	@echo " TypeScript code formatted"

lint: lint-backend lint-web ## Lint all code
	@echo " All code linted"

lint-backend: plugin-v2-contract-gate ## Lint Python code
	@echo " Linting Python code..."
	uv run python scripts/check_refresh_select_execute.py
	uv run python scripts/check-i18n-gettext.py
	uv run python scripts/check_file_size_ratchet.py
	uv run ruff check src/ sdk/ plugins/business plugins/adapters
	uv run mypy --explicit-package-bases src/ plugins/business/*/backend plugins/business/agent/engine plugins/adapters/channels/*/backend --ignore-missing-imports
	uv run pyright
	@echo " Python code linted"

guard-refresh-select: ## Check wrapped execute(select(...)) usage
	@echo " Checking wrapped ORM select execute usage..."
	uv run python scripts/check_refresh_select_execute.py
	@echo " Wrapped ORM select execute usage verified"

lint-web: ## Lint TypeScript code
	@echo " Linting TypeScript code..."
	node scripts/check-i18n-literals.mjs
	cd web && $(PNPM) run lint
	cd web && $(PNPM) run type-check
	@echo " TypeScript code linted"

type-check: type-check-mypy type-check-pyright ## Type check all code

type-check-mypy: ## Run mypy type checking
	@echo " Running mypy..."
	uv run mypy --explicit-package-bases src/ plugins/business/*/backend plugins/business/agent/engine plugins/adapters/channels/*/backend --ignore-missing-imports
	@echo " mypy passed"

type-check-pyright: ## Run pyright type checking
	@echo " Running pyright..."
	uv run pyright
	@echo " pyright passed"

check: format lint test ## Run all quality checks
	@echo " All quality checks passed"

# =============================================================================
# Code Generation
# =============================================================================

plugin-v2-contract-gate: ## Verify generated V2 catalogs and contract completeness
	@echo " Verifying protocol-v2 plugin contracts..."
	@if [ ! -f web/node_modules/typescript/package.json ] && [ ! -d scripts/node_modules/typescript ]; then \
		mkdir -p /tmp/memstack-contract-typescript; \
		npm install --prefix /tmp/memstack-contract-typescript typescript@5.9.3 --no-save --no-package-lock; \
		ln -sfn /tmp/memstack-contract-typescript/node_modules scripts/node_modules; \
	fi
	uv run python scripts/check_plugin_contract_completeness_v2.py
	@echo " Protocol-v2 plugin contracts verified"

plugin-docs: ## Generate developer-facing plugin catalog docs
	@echo " Generating plugin developer docs..."
	uv run python scripts/generate_plugin_docs_v2.py
	@echo " Plugin developer docs generated"

plugin-docs-check: ## Verify generated plugin developer docs are current
	@echo " Checking plugin developer docs..."
	uv run python scripts/generate_plugin_docs_v2.py --check
	@echo " Plugin developer docs verified"

generate-event-types: ## Generate TypeScript event types from Python
	@echo " Generating TypeScript event types..."
	uv run python scripts/generate_event_types.py
	@echo " TypeScript event types generated"

# =============================================================================
# Internationalization (i18n)
# =============================================================================
.PHONY: i18n-extract i18n-update i18n-compile i18n-init-locale

I18N_LOCALES_DIR := src/infrastructure/i18n/locales
I18N_BABEL_CFG := src/infrastructure/i18n/babel.cfg
I18N_POT := $(I18N_LOCALES_DIR)/messages.pot

i18n-extract: ## Extract translatable strings into messages.pot
	@echo " Extracting translatable strings..."
	uv run pybabel extract -F $(I18N_BABEL_CFG) -o $(I18N_POT) src/
	@echo " Wrote $(I18N_POT)"

i18n-update: i18n-extract ## Update existing locale catalogs from messages.pot
	@echo " Updating catalogs..."
	uv run pybabel update -i $(I18N_POT) -d $(I18N_LOCALES_DIR) -D messages
	@echo " Catalogs updated; review .po diffs and translate new msgstr entries"

i18n-compile: ## Compile .po -> .mo for all locales
	@echo " Compiling catalogs..."
	uv run pybabel compile -d $(I18N_LOCALES_DIR) -D messages
	@echo " Catalogs compiled"

i18n-init-locale: ## Initialize a new locale catalog (usage: make i18n-init-locale LOCALE=ja_JP)
	@if [ -z "$(LOCALE)" ]; then echo "Usage: make i18n-init-locale LOCALE=<code>"; exit 1; fi
	uv run pybabel init -i $(I18N_POT) -d $(I18N_LOCALES_DIR) -D messages -l $(LOCALE)

# =============================================================================
# Git Hooks
# =============================================================================
.PHONY: hooks-install hooks-uninstall guard-refresh-select

hooks-install: ## Install git hooks (requires git)
	@echo " Installing git hooks..."
	@git config core.hooksPath .githooks
	@chmod +x .githooks/pre-commit
	@chmod +x .githooks/commit-msg
	@echo " Git hooks installed (pre-commit checks staged code, commit-msg enforces Conventional Commit subjects)"

hooks-uninstall: ## Uninstall git hooks (restore default hooks path)
	@echo " Uninstalling git hooks..."
	@git config --unset core.hooksPath || true
	@echo " Git hooks uninstalled"

# =============================================================================
# Database
# =============================================================================

db-wait: ## Wait for PostgreSQL to be ready (up to 30s)
	@echo "  Waiting for PostgreSQL to be ready..."
	@for i in $$(seq 1 30); do \
		if $(COMPOSE_CMD) exec -T postgres pg_isready -U postgres >/dev/null 2>&1; then \
			echo " PostgreSQL is ready"; \
			exit 0; \
		fi; \
		sleep 1; \
	done; \
	echo " PostgreSQL did not become ready in 30s"; \
	exit 1

db-init: db-wait ## Initialize database (create if not exists)
	@echo "  Initializing database..."
	@echo " Enabling pgvector extension..."
	@$(COMPOSE_CMD) exec -T postgres psql -U postgres -c "CREATE EXTENSION IF NOT EXISTS vector;" 2>/dev/null || true
	@if $(COMPOSE_CMD) exec -T postgres psql -U postgres -lqt | grep -q memstack; then \
		echo " Database 'memstack' already exists"; \
	else \
		echo "Creating database 'memstack'..."; \
		$(COMPOSE_CMD) exec -T postgres psql -U postgres -c "CREATE DATABASE memstack;"; \
		echo " Enabling pgvector extension in memstack database..."; \
		$(COMPOSE_CMD) exec -T postgres psql -U postgres -d memstack -c "CREATE EXTENSION IF NOT EXISTS vector;" 2>/dev/null || true; \
		echo " Database created"; \
	fi
	@echo " Database ready (Run 'make db-schema' or 'make db-migrate' to initialize schema)"

db-reset: ## Reset database (WARNING: deletes all data)
	@echo "  WARNING: This will delete all data!"
	@read -p "Are you sure? [y/N] " -n 1 -r; \
	echo; \
	if [[ $$REPLY =~ ^[Yy]$$ ]]; then \
		echo "  Dropping database..."; \
		docker compose exec -T postgres psql -U postgres -c "DROP DATABASE IF EXISTS memstack;"; \
		echo " Creating new database..."; \
		docker compose exec -T postgres psql -U postgres -c "CREATE DATABASE memstack;"; \
		echo " Enabling pgvector extension..."; \
		docker compose exec -T postgres psql -U postgres -d memstack -c "CREATE EXTENSION IF NOT EXISTS vector;"; \
		echo " Initializing schema..."; \
		$(MAKE) db-schema; \
		echo " Database reset completed"; \
		echo ""; \
		echo " Default credentials (auto-created on next 'make dev'):"; \
		echo "   Admin: admin@memstack.ai / adminpassword"; \
		echo "   User:  user@memstack.ai  / userpassword"; \
	else \
		echo " Aborted"; \
	fi

db-shell: ## Open PostgreSQL shell
	@echo " Opening PostgreSQL shell..."
	docker compose exec postgres psql -U postgres memstack

db-schema: ## Initialize or upgrade the database through Alembic migrations
	@echo "  Initializing database schema..."
	@PYTHONPATH=. uv run python -c \
		"import asyncio; from src.infrastructure.adapters.secondary.persistence.database import initialize_database; asyncio.run(initialize_database())"
	@echo " Schema initialized"
	@echo " All Alembic migrations applied, including Workspace Core schema."

db-migrate: ## Run Alembic migrations (upgrade to latest)
	@echo " Running database migrations..."
	PYTHONPATH=. uv run alembic upgrade head
	@echo " Migrations applied"

db-migrate-new: ## Generate new Alembic migration (usage: make db-migrate-new MSG="add_users_table")
	@echo " Generating new migration..."
	PYTHONPATH=. uv run alembic revision --autogenerate -m "$(MSG)"
	@echo " Migration generated. Please review the generated file in alembic/versions/"

db-migrate-rollback: ## Rollback last migration
	@echo " Rolling back last migration..."
	PYTHONPATH=. uv run alembic downgrade -1
	@echo " Rollback completed"

db-status: ## Show Alembic migration status
	@echo " Migration status:"
	@PYTHONPATH=. uv run alembic current
	@echo ""
	@echo " Pending migrations:"
	@PYTHONPATH=. uv run alembic history --verbose | head -20

db-history: ## Show full migration history
	@PYTHONPATH=. uv run alembic history --verbose

db-migrate-messages: ## Migrate messages table to unified event timeline (one-time migration)
	@echo " Migrating messages to unified event timeline..."
	@PYTHONPATH=. uv run python -c \
		"import asyncio; from src.infrastructure.adapters.secondary.persistence.database import migrate_messages_to_events; asyncio.run(migrate_messages_to_events())"
	@echo " Migration completed"

# =============================================================================
# Docker
# =============================================================================

docker-up: ## Start all Docker services
	@echo " Starting Docker services..."
	@$(COMPOSE_ALL) up -d
	@echo " Docker services started"
	@echo "   API: http://localhost:8000"
	@echo "   Web: http://localhost:3000"
	@echo "   Neo4j: http://localhost:7474"
	@$(COMPOSE_CMD) ps

docker-down: ## Stop all Docker services
	@echo " Stopping Docker services..."
	@$(COMPOSE_ALL) down
	@echo " Docker services stopped"

drone-up: ## Start optional Drone server and Docker runner
	@echo " Starting Drone CI services..."
	@$(COMPOSE_DRONE) --profile drone up -d drone-server drone-runner-docker
	@echo " Drone services started"
	@echo "   Drone UI/API: http://localhost:$${DRONE_SERVER_PORT:-8080}"
	@echo "   Runner dashboard: http://localhost:$${DRONE_RUNNER_PORT:-3001}"

drone-down: ## Stop optional Drone services
	@echo " Stopping Drone CI services..."
	@$(COMPOSE_DRONE) --profile drone stop drone-runner-docker drone-server
	@echo " Drone services stopped"

drone-logs: ## Follow Drone service logs
	@$(COMPOSE_DRONE) --profile drone logs -f drone-server drone-runner-docker

ray-up: ## Start Ray cluster (production mode - uses built images)
	@echo " Starting Ray cluster (production mode)..."
	@$(DEV_BUILD_CMD) --repo "$(CURDIR)" --service ray-head -- $(COMPOSE_ALL)
	@$(COMPOSE_ALL) up -d --no-build ray-head ray-worker
	@echo " Ray cluster started"
	@echo "   Ray Dashboard: http://localhost:8265"

ray-up-dev: ## Start Ray cluster in development mode (with live code reloading)
	@echo " Starting Ray cluster in development mode..."
	@echo "   - Local code changes will be reflected immediately"
	@echo "   - No need to rebuild images during development"
	@$(DEV_BUILD_CMD) --repo "$(CURDIR)" --service ray-head -- $(COMPOSE_DEV)
	@$(COMPOSE_DEV) up -d --no-build ray-head ray-worker
	@echo " Ray cluster started (development mode)"
	@echo "   Ray Dashboard: http://localhost:8265"
	@echo "   Tip: Use 'make ray-reload' to restart services after code changes"

ray-reload: ## Reload Ray services to pick up code changes (faster than rebuild)
	@echo " Reloading Ray services..."
	@$(COMPOSE_DEV) stop --timeout $(DEV_STOP_TIMEOUT) agent-actor-worker ray-worker ray-head
	@$(MAKE) dev-compute
	@echo " Ray services reloaded"
	@echo "   Current code changes are now active"

ray-rebuild: ## Rebuild Ray images (use when dependencies change)
	@echo " Rebuilding Ray images..."
	@$(DEV_BUILD_CMD) --no-cache --repo "$(CURDIR)" --service ray-head -- $(COMPOSE_ALL)
	@echo " Ray images rebuilt"
	@echo "   Start with: make ray-up or make ray-up-dev"

ray-logs: ## Show Ray service logs
	@$(COMPOSE_ALL) logs -f ray-head ray-worker

ray-down: ## Stop Ray cluster
	@echo " Stopping Ray cluster..."
	@$(COMPOSE_DEV) stop --timeout $(DEV_STOP_TIMEOUT) agent-actor-worker ray-worker ray-head
	@echo " Ray cluster stopped"

agent-actor-up: ## Start agent actor worker
	@echo " Starting agent actor worker..."
	@$(DEV_BUILD_CMD) --repo "$(CURDIR)" --service ray-head -- $(COMPOSE_DEV)
	@$(COMPOSE_DEV) up -d --no-build agent-actor-worker
	@echo " Agent actor worker started"

docker-logs: ## Show Docker service logs
	@$(COMPOSE_ALL) logs -f

docker-build: ## Build Docker images
	@echo " Building Docker images..."
	@$(COMPOSE_ALL) build
	@echo " Docker images built"

docker-restart: docker-down docker-up ## Restart Docker services

docker-clean: ## Clean up containers, volumes, and orphans
	@echo " Cleaning Docker containers and volumes..."
	@$(COMPOSE_ALL) down -v --remove-orphans
	@echo " Docker containers and volumes cleaned"

reranker-build: ## Build local reranker API image
	@echo " Building reranker image..."
	@$(COMPOSE_RERANKER_CMD) build reranker
	@echo " Reranker image built"

reranker-up: ## Start local reranker API
	@echo " Starting local reranker API..."
	@if [ "$$(uname -s)" = "Darwin" ]; then \
		mkdir -p logs; \
		if command -v tmux >/dev/null 2>&1 && tmux has-session -t "$(RERANKER_TMUX_SESSION)" 2>/dev/null; then \
			echo " Reranker API already running via tmux session $(RERANKER_TMUX_SESSION)"; \
		elif [ -f "$(RERANKER_PID)" ] && kill -0 $$(cat "$(RERANKER_PID)") 2>/dev/null; then \
			echo " Reranker API already running via shell (PID: $$(cat "$(RERANKER_PID)"))"; \
		else \
			rm -f "$(RERANKER_PID)"; \
			$(COMPOSE_RERANKER_CMD) down >/dev/null 2>&1 || true; \
			if lsof -nP -iTCP:$(RERANKER_PORT) -sTCP:LISTEN >/dev/null 2>&1; then \
				echo " Port $(RERANKER_PORT) is already in use. Stop that process or set RERANKER_PORT=<port>."; \
				exit 1; \
			fi; \
			if command -v tmux >/dev/null 2>&1; then \
				tmux new-session -d -s "$(RERANKER_TMUX_SESSION)" -c "$(CURDIR)" \
					'env LOG_LEVEL="$(RERANKER_LOG_LEVEL)" RERANK_BATCH_SIZE="$(RERANK_BATCH_SIZE)" RERANK_HOST="$(RERANK_HOST)" RERANK_MAX_LENGTH="$(RERANK_MAX_LENGTH)" RERANK_MODEL_ID="$(RERANK_MODEL_ID)" RERANK_PORT="$(RERANKER_PORT)" TOKENIZERS_PARALLELISM=false $(RERANKER_SHELL_CMD) > "$(RERANKER_LOG)" 2>&1'; \
				tmux display-message -p -t "$(RERANKER_TMUX_SESSION)" "#{pane_pid}" > "$(RERANKER_PID)"; \
				echo " Reranker API starting via tmux shell on macOS (MPS if available)"; \
				echo "   tmux: $(RERANKER_TMUX_SESSION)"; \
			else \
				nohup env \
					LOG_LEVEL="$(RERANKER_LOG_LEVEL)" \
					RERANK_BATCH_SIZE="$(RERANK_BATCH_SIZE)" \
					RERANK_HOST="$(RERANK_HOST)" \
					RERANK_MAX_LENGTH="$(RERANK_MAX_LENGTH)" \
					RERANK_MODEL_ID="$(RERANK_MODEL_ID)" \
					RERANK_PORT="$(RERANKER_PORT)" \
					TOKENIZERS_PARALLELISM=false \
					$(RERANKER_SHELL_CMD) > "$(RERANKER_LOG)" 2>&1 & \
				echo $$! > "$(RERANKER_PID)"; \
				echo " Reranker API starting via shell on macOS (MPS if available)"; \
			fi; \
			echo "   PID: $$(cat "$(RERANKER_PID)")"; \
		fi; \
	else \
		$(COMPOSE_RERANKER_CMD) up -d reranker; \
		echo " Reranker API starting via Docker"; \
	fi
	@echo "   API: $(RERANKER_URL)"
	@echo "   Health: $(RERANKER_URL)/health"
	@echo "   Logs: make reranker-logs"
	@echo "   Smoke test: make reranker-test"

reranker-down: ## Stop local reranker API
	@echo " Stopping local reranker API..."
	@if [ "$$(uname -s)" = "Darwin" ]; then \
		if command -v tmux >/dev/null 2>&1 && tmux has-session -t "$(RERANKER_TMUX_SESSION)" 2>/dev/null; then \
			tmux kill-session -t "$(RERANKER_TMUX_SESSION)"; \
			rm -f "$(RERANKER_PID)"; \
			echo " Shell reranker tmux session stopped"; \
		elif [ -f "$(RERANKER_PID)" ]; then \
			PID=$$(cat "$(RERANKER_PID)"); \
			kill -TERM $$PID 2>/dev/null || true; \
			sleep 1; \
			kill -0 $$PID 2>/dev/null && kill -9 $$PID 2>/dev/null || true; \
			rm -f "$(RERANKER_PID)"; \
			echo " Shell reranker stopped"; \
		else \
			echo "  No shell reranker PID file found"; \
		fi; \
	fi
	@$(COMPOSE_RERANKER_CMD) down 2>/dev/null || true
	@echo " Reranker API stopped"

reranker-restart: reranker-down reranker-up ## Restart local reranker API

reranker-logs: ## Follow local reranker API logs
	@if [ "$$(uname -s)" = "Darwin" ]; then \
		test -f "$(RERANKER_LOG)" || { echo " No shell reranker log found at $(RERANKER_LOG)"; exit 1; }; \
		tail -f "$(RERANKER_LOG)"; \
	else \
		$(COMPOSE_RERANKER_CMD) logs -f reranker; \
	fi

reranker-status: ## Show local reranker API container status
	@if [ "$$(uname -s)" = "Darwin" ]; then \
		echo "Mode: shell (macOS)"; \
		if command -v tmux >/dev/null 2>&1 && tmux has-session -t "$(RERANKER_TMUX_SESSION)" 2>/dev/null; then \
			echo "Status: running (tmux: $(RERANKER_TMUX_SESSION), pane PID: $$(tmux display-message -p -t "$(RERANKER_TMUX_SESSION)" "#{pane_pid}"))"; \
		elif [ -f "$(RERANKER_PID)" ] && kill -0 $$(cat "$(RERANKER_PID)") 2>/dev/null; then \
			echo "Status: running (PID: $$(cat "$(RERANKER_PID)"))"; \
		else \
			echo "Status: not running"; \
		fi; \
		lsof -nP -iTCP:$(RERANKER_PORT) -sTCP:LISTEN 2>/dev/null || true; \
	else \
		$(COMPOSE_RERANKER_CMD) ps reranker; \
	fi

reranker-test: ## Smoke-test local reranker API
	@echo " Waiting for reranker API at $(RERANKER_URL)..."
	@for i in $$(seq 1 90); do \
		if curl -fsS "$(RERANKER_URL)/health" >/dev/null 2>&1; then \
			echo " Reranker API is healthy"; \
			break; \
		fi; \
		if [ "$$i" = "90" ]; then \
			echo " Reranker API did not become healthy"; \
			if [ "$$(uname -s)" = "Darwin" ]; then \
				tail -n 80 "$(RERANKER_LOG)" 2>/dev/null || true; \
			else \
				$(COMPOSE_RERANKER_CMD) logs --tail=80 reranker; \
			fi; \
			exit 1; \
		fi; \
		sleep 2; \
	done
	@curl -fsS "$(RERANKER_URL)/rerank" \
		-H "Content-Type: application/json" \
		-d '{"query":"Where is Paris?","documents":["Paris is the capital of France.","Python is a programming language.","Beijing is the capital of China."],"top_n":2}' \
		| python3 -m json.tool

# =============================================================================
# Observability Stack (OpenTelemetry, Jaeger, Prometheus, Grafana)
# =============================================================================

obs-start: ## Start observability services with shared backend middleware
	@echo " Starting observability stack..."
	@$(COMPOSE_CMD) -f $(COMPOSE_OBS) up -d $(OBS_SHARED_SERVICES) $(OBS_STACK_SERVICES)
	@echo " Observability services started"
	@$(MAKE) obs-ui

obs-stop: ## Stop observability services
	@echo " Stopping observability services..."
	@$(COMPOSE_CMD) -f $(COMPOSE_OBS) stop $(OBS_STACK_SERVICES) 2>/dev/null || true
	@echo " Observability services stopped"

obs-status: ## Show observability service status
	@echo " Observability Service Status"
	@echo "==============================="
	@$(COMPOSE_CMD) -f $(COMPOSE_OBS) ps $(OBS_SHARED_SERVICES) $(OBS_STACK_SERVICES) 2>/dev/null || echo "  Services not running"
	@echo ""
	@echo "Port Status:"
	@lsof -i :16686 2>/dev/null | grep -q LISTEN && echo "  16686 (Jaeger UI):         In use" || echo "  16686 (Jaeger UI):         Free"
	@lsof -i :4317 2>/dev/null | grep -q LISTEN && echo "  4317  (OTLP gRPC):         In use" || echo "  4317  (OTLP gRPC):         Free"
	@lsof -i :4318 2>/dev/null | grep -q LISTEN && echo "  4318  (OTLP HTTP):         In use" || echo "  4318  (OTLP HTTP):         Free"
	@lsof -i :9090 2>/dev/null | grep -q LISTEN && echo "  9090  (Prometheus):        In use" || echo "  9090  (Prometheus):        Free"
	@lsof -i :3003 2>/dev/null | grep -q LISTEN && echo "  3003  (Grafana):           In use" || echo "  3003  (Grafana):           Free"

obs-logs: ## Show observability service logs
	@echo " Showing observability logs (Ctrl+C to exit)..."
	@$(COMPOSE_CMD) -f $(COMPOSE_OBS) logs -f $(OBS_STACK_SERVICES)

obs-ui: ## Show observability UI URLs
	@echo " Observability UI"
	@echo "===================="
	@echo "   Jaeger UI:        http://localhost:16686"
	@echo "   Prometheus:       http://localhost:9090"
	@echo "   Grafana:          http://localhost:3003 (admin/admin)"
	@echo "   Langfuse UI:      http://localhost:$${LANGFUSE_PORT:-3004}"
	@echo "   OTLP Endpoint:    http://localhost:4318 (HTTP), grpc://localhost:4317 (gRPC)"
	@echo ""
	@echo " Set environment variables to enable OTel in the API:"
	@echo "   export OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4318"
	@echo "   export ENABLE_TELEMETRY=true"

# =============================================================================
# Sandbox MCP Server - All-in-one development environment
# =============================================================================
# Services: MCP Server (8765), noVNC Desktop (6080), Web Terminal (7681)
# Usage: VNC=x11vnc make sandbox-run  (for x11vnc fallback)
# =============================================================================

SANDBOX_PORT?=8765
SANDBOX_DESKTOP_PORT?=6080
SANDBOX_TERMINAL_PORT?=7681
SANDBOX_NAME?=sandbox-mcp-server
SANDBOX_WORKSPACE_VOLUME?=sandbox-workspace
SANDBOX_VNC?=tigervnc
DESKTOP_RESOLUTION?=1920x1080
ROOT?=0

sandbox-build: ## Build sandbox Docker image
	@echo "  Building sandbox image..."
	cd plugins/business/environments/sandbox-mcp-server && docker build -t $(SANDBOX_NAME):latest .
	@echo " Sandbox image built"

sandbox-run: ## Start sandbox (VNC=x11vnc for fallback)
	@echo " Starting sandbox (VNC: $(SANDBOX_VNC))..."
	@if docker ps --format '{{.Names}}' | grep -q "^$(SANDBOX_NAME)$$"; then \
		echo "  Already running. Stop with: make sandbox-stop"; \
	else \
		: "$${SANDBOX_SERVICE_AUTH_TOKEN:?Set SANDBOX_SERVICE_AUTH_TOKEN for the sandbox session}"; \
		export MCP_STATIC_TOKEN="$$SANDBOX_SERVICE_AUTH_TOKEN"; \
		docker run -d --name $(SANDBOX_NAME) \
			-p 127.0.0.1:$(SANDBOX_PORT):8765 \
			-p 127.0.0.1:$(SANDBOX_DESKTOP_PORT):6080 \
			-p 127.0.0.1:$(SANDBOX_TERMINAL_PORT):7681 \
			-v $(SANDBOX_WORKSPACE_VOLUME):/workspace \
			--cap-drop=ALL --security-opt=no-new-privileges \
			--security-opt=seccomp=plugins/business/environments/sandbox-mcp-server/docker/seccomp-profile.json \
			-e SANDBOX_SERVICE_AUTH_TOKEN -e MCP_STATIC_TOKEN \
			-e VNC_SERVER_TYPE=$(SANDBOX_VNC) \
			-e DESKTOP_RESOLUTION=$(DESKTOP_RESOLUTION) \
			--memory=4g --cpus=3 --shm-size=1g \
			$(SANDBOX_NAME):latest && \
		sleep 3 && \
		echo " Sandbox started" && \
		echo "   MCP:     ws://localhost:$(SANDBOX_PORT)" && \
		echo "   Desktop: http://localhost:$(SANDBOX_DESKTOP_PORT)/vnc.html" && \
		echo "   Terminal: http://localhost:$(SANDBOX_TERMINAL_PORT)"; \
	fi

sandbox-stop: ## Stop sandbox container
	@docker stop $(SANDBOX_NAME) 2>/dev/null && docker rm $(SANDBOX_NAME) 2>/dev/null && echo " Sandbox stopped" || echo "  Not running"

sandbox-restart: sandbox-stop sandbox-run ## Restart sandbox

sandbox-status: ## Show sandbox status and processes
	@echo " Sandbox Status"
	@echo "================"
	@if docker ps --format '{{.Names}}' | grep -q "^$(SANDBOX_NAME)$$"; then \
		echo "Status:  Running"; \
		docker exec $(SANDBOX_NAME) bash -c 'echo "VNC: $$VNC_SERVER_TYPE"' 2>/dev/null; \
		echo ""; \
		echo "Processes:"; \
		docker exec $(SANDBOX_NAME) ps aux | grep -E "vnc|xfce|ttyd|mcp" | grep -v grep || true; \
		echo ""; \
		echo "Health:"; \
		curl -s http://localhost:$(SANDBOX_PORT)/health | jq -c . 2>/dev/null || echo "  Health check failed"; \
	else \
		echo "Status:  Not running"; \
	fi

sandbox-logs: ## Show sandbox logs
	@docker logs -f $(SANDBOX_NAME) 2>/dev/null || echo "  Not running"

sandbox-shell: ## Open shell (ROOT=1 for root)
	@if [ "$(ROOT)" = "1" ]; then \
		docker exec -it -u root $(SANDBOX_NAME) bash 2>/dev/null || echo "  Not running"; \
	else \
		docker exec -it $(SANDBOX_NAME) bash 2>/dev/null || echo "  Not running"; \
	fi

sandbox-clean: ## Remove container and volume
	@docker stop $(SANDBOX_NAME) 2>/dev/null || true
	@docker rm $(SANDBOX_NAME) 2>/dev/null || true
	@docker volume rm sandbox-workspace 2>/dev/null || true
	@echo " Sandbox cleaned"

sandbox-reset: sandbox-clean sandbox-build ## Clean and rebuild

sandbox-test: ## Run validation tests
	@echo " Running sandbox validation..."
	@docker exec $(SANDBOX_NAME) bash -c '\
		echo "=== VNC Config ===" && \
		test -f /etc/vnc/test-vnc-config.sh && bash /etc/vnc/test-vnc-config.sh || echo "VNC test not found"; \
		echo ""; \
		echo "=== Complete Setup ===" && \
		test -f /etc/vnc/test-complete-setup.sh && bash /etc/vnc/test-complete-setup.sh || echo "Setup test not found"' \
		2>/dev/null || echo "  Sandbox not running"

# =============================================================================
# Production
# =============================================================================

desktop: ## Build installable desktop client
	@$(MAKE) -C $(AGISTACK_DIR) desktop

desktop-bundle: ## Build desktop client bundle
	@$(MAKE) -C $(AGISTACK_DIR) desktop-bundle

desktop-bundle-smoke: ## Verify desktop bundle artifacts
	@$(MAKE) -C $(AGISTACK_DIR) desktop-bundle-smoke

run-desktop: ## Start desktop client in development mode
	@$(MAKE) -C $(AGISTACK_DIR) run-desktop

run-desktop-electron: ## Start the Electron desktop client (compatibility alias)
	@$(MAKE) -C $(AGISTACK_DIR) run-desktop-electron

desktop-electron-frontend: ## Build Electron main, preload, and renderer
	@$(MAKE) -C $(AGISTACK_DIR) desktop-electron-frontend

build: build-backend build-web ## Build all for production
	@echo " Build completed"

build-backend: ## Build backend for production
	@echo "  Building backend..."
	@echo " Backend built"

build-web: ## Build web frontend for production
	@echo "  Building web frontend..."
	cd web && $(PNPM) run build
	@echo " Web frontend built"

serve: ## Serve the new standalone project using deployment-provided release inputs
	PACKAGE_KERNEL_DATABASE_MODE=standalone PACKAGE_KERNEL_BOOTSTRAP_DIRECTORY="$${PACKAGE_KERNEL_BOOTSTRAP_DIRECTORY:-/run/memstack-initial}" uv run uvicorn src.host.transport.package_kernel:create_app --factory --host 0.0.0.0 --port 8000 --workers 4

serve-full: ## Serve a full-stack database
	@echo " Starting production server..."
	uv run uvicorn src.infrastructure.adapters.primary.web.main:app --host 0.0.0.0 --port 8000 --workers 4

# =============================================================================
# Helm
# =============================================================================

helm-build-images: ## Build local Docker images for Docker Desktop Kubernetes
	@echo " Building Helm validation images..."
	docker build -t memstack-kernel:latest -f Dockerfile.kernel .
	$(PNPM) --dir web run build:project-packages
	docker build -t memstack-package-web:latest -f web/Dockerfile.project-packages web
	@echo " Helm validation images built"

helm-lint: ## Lint the Helm chart
	helm lint $(HELM_CHART)

helm-package: helm-lint ## Package the Helm chart
	@mkdir -p $(HELM_PACKAGE_DIR)
	helm package $(HELM_CHART) --destination $(HELM_PACKAGE_DIR)

helm-install-dev: ## Install/upgrade the chart into the current Kubernetes context
	helm upgrade --install $(HELM_RELEASE) $(HELM_CHART) \
		--namespace $(HELM_NAMESPACE) \
		--create-namespace \
		--wait \
		--timeout $(HELM_TIMEOUT)

helm-test-dev: ## Run Helm tests for the dev release
	helm test $(HELM_RELEASE) --namespace $(HELM_NAMESPACE) --logs --timeout $(HELM_TIMEOUT)

helm-verify-dev: helm-build-images helm-package helm-install-dev helm-test-dev ## Full local Helm verification
	@echo " Helm package verified in Kubernetes"

helm-uninstall-dev: ## Uninstall the dev Helm release
	helm uninstall $(HELM_RELEASE) --namespace $(HELM_NAMESPACE) || true

# =============================================================================
# Utilities
# =============================================================================

disk-usage: ## Report reclaimable build caches without deleting files
	python3 scripts/dev_disk.py

clean-cache: ## Reclaim idle Rust incremental caches; keep compiled dependencies
	python3 scripts/dev_disk.py --group rust-incremental --apply

clean-build-cache: ## Reclaim idle Rust build caches; next build recompiles dependencies
	python3 scripts/dev_disk.py --group rust-build --apply

clean: clean-backend clean-web clean-cache ## Clean development artifacts; preserve logs and Docker data
	@echo " Development artifacts cleaned; logs and Docker data preserved"

clean-backend: ## Clean backend build artifacts
	@echo " Cleaning backend artifacts..."
	rm -rf .pytest_cache
	rm -rf .ruff_cache
	rm -rf .mypy_cache
	rm -rf htmlcov
	rm -rf .coverage
	rm -rf dist
	rm -rf build
	rm -rf *.egg-info
	find src scripts sdk -type d -name __pycache__ -prune -exec rm -rf {} +
	find src scripts sdk -type f -name "*.pyc" -delete
	find src scripts sdk -type f -name "*.pyo" -delete
	@echo " Backend artifacts cleaned"

clean-web: ## Clean web build artifacts
	@echo " Cleaning web artifacts..."
	@test ! -L web || { echo "Refusing to clean through a linked web directory" >&2; exit 1; }
	rm -rf web/dist
	@echo " Web artifacts cleaned"

clean-docker: ## Clean Docker volumes
	@echo " Cleaning Docker volumes..."
	@docker compose down -v 2>/dev/null || echo "No Docker volumes to clean"
	@echo " Docker volumes cleaned"

clean-logs: ## Clean log files
	@echo " Cleaning logs..."
	rm -rf logs
	@echo " Logs cleaned"

shell: ## Open Python shell in project environment
	@echo " Opening Python shell..."
	uv run python

shell-ipython: ## Open IPython shell in project environment
	@echo " Opening IPython shell..."
	uv run ipython

get-api-key: ## Show API key information
	@echo " API Key Information:"
	@echo ""
	@echo "To get an API key, you need to:"
	@echo "1. Start the dev server: make dev"
	@echo "2. Register a user at http://localhost:8000/docs#/auth/register"
	@echo "3. Login at http://localhost:8000/docs#/auth/login"
	@echo "4. Copy the access_token from the response"
	@echo ""
	@echo "Then use it in your requests:"
	@echo "  Authorization: Bearer <your-token>"

# =============================================================================
# Test Data Generation
# =============================================================================

COUNT?=50
USER_NAME?="Alice Johnson"
PROJECT_NAME?="Alpha Research"
DAYS?=7

test-data: ## Generate test data (default: 50 random episodes)
	@echo " Generating test data..."
	uv run python scripts/generate_test_data.py --count $(COUNT) --mode random
	@echo " Test data generated"

test-data-user: ## Generate user activity series
	@echo " Generating user activity data..."
	uv run python scripts/generate_test_data.py --mode user-series --user-name "$(USER_NAME)" --days $(DAYS)
	@echo " User activity data generated"

test-data-collab: ## Generate project collaboration data
	@echo " Generating collaboration data..."
	uv run python scripts/generate_test_data.py --mode collaboration --project-name "$(PROJECT_NAME)" --days $(DAYS)
	@echo " Collaboration data generated"

# =============================================================================
# SDK Commands
# =============================================================================

sdk-install: ## Install SDK in development mode
	@echo " Installing SDK..."
	cd sdk/python && pip install -e ".[dev]"
	@echo " SDK installed"

sdk-test: ## Run SDK tests
	@echo " Testing SDK..."
	cd sdk/python && pytest tests/ --cov=memstack --cov-report=term-missing
	@echo " SDK tests completed"

sdk-build: ## Build SDK package
	@echo "  Building SDK..."
	cd sdk/python && python -m build
	@echo " SDK built"

plugin-build-all: plugin-v2-contract-gate ## Validate protocol-v2 plugin artifacts
	@echo " Protocol-v2 plugin artifact validation complete"

# =============================================================================
# CI/CD Support
# =============================================================================

ci: lint test build ## Run complete CI pipeline (lint + test + build)
	@echo " CI pipeline completed"

# =============================================================================
# Miscellaneous
# =============================================================================

.DEFAULT_GOAL := help
