"""Subprocess entry point for local agent chat execution."""

from __future__ import annotations

import argparse
import asyncio
import json
import logging
import os
import sys
from pathlib import Path
from typing import TYPE_CHECKING, Any

from src.application.services.publication_archive_loader_v2 import load_agent_generation_archives_v2

if TYPE_CHECKING:
    from plugins.business.agent.engine.react.project_react_agent import (
        ProjectAgentConfig,
        ProjectReActAgent,
    )
    from src.infrastructure.agent.actor.types import ProjectAgentActorConfig

# Detached local workspace workers are long-lived subprocesses. Avoid retaining
# idle DB connections in every worker process.
_ = os.environ.setdefault("MEMSTACK_POSTGRES_POOL_MODE", "null")

logger = logging.getLogger(__name__)


def _initialize_local_worker_telemetry() -> bool:
    """Initialize process-local Langfuse/LiteLLM observability."""
    try:
        from src.infrastructure.telemetry.config import configure_langfuse_llm_observability

        return configure_langfuse_llm_observability()
    except Exception:
        logger.warning("Failed to initialize local worker telemetry", exc_info=True)
        return False


def _shutdown_local_worker_telemetry() -> None:
    """Flush telemetry before the worker exits with os._exit."""
    try:
        from src.infrastructure.telemetry import shutdown_telemetry

        shutdown_telemetry()
    except Exception:
        logger.debug("Failed to shutdown local worker telemetry", exc_info=True)


async def _run(request_file: Path) -> int:
    from plugins.business.agent.backend.builtin.agent_worker_runtime import (
        agent_worker_graph_runtime_factory_v2,
        agent_worker_redis_runtime_factory_v2,
        agent_worker_sandbox_runtime_factory_v2,
        agent_worker_workspace_core_runtime_factory_v2,
    )
    from plugins.business.agent.engine.react.project_react_agent import ProjectReActAgent
    from src.application.services.agent.runtime_bootstrapper import AgentRuntimeBootstrapper
    from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
    from src.infrastructure.agent.actor.execution import execute_project_chat
    from src.infrastructure.agent.actor.types import ProjectAgentActorConfig, ProjectChatRequest
    from src.infrastructure.plugins.v2.agent_worker_lifecycle_transport_v2 import (
        AgentWorkerLifecycleTransportV2,
    )
    from src.infrastructure.plugins.v2.boundary import (
        OPERATION_IDENTITY_SERVICE_V2,
        OPERATION_METADATA_SERVICE_V2,
    )
    from src.infrastructure.plugins.v2.builtin_modules import builtin_runtime_definitions_v2
    from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
    from src.infrastructure.plugins.v2.runtime_host import DataPlaneGenerationAdmissionV2

    _initialize_local_worker_telemetry()

    payload = _load_payload(request_file)
    config = ProjectAgentActorConfig(**payload["config"])
    request = ProjectChatRequest(**payload["request"])

    try:
        request_file.unlink(missing_ok=True)
    except Exception:
        logger.debug("Failed to remove local chat request file %s", request_file, exc_info=True)

    try:
        bootstrapper = AgentRuntimeBootstrapper()
        agent = ProjectReActAgent(_agent_config_from_actor_config(config))
        _attach_plan_repository(agent)
        admission = DataPlaneGenerationAdmissionV2(
            builtin_runtime_definitions_v2(
                agent_lifecycle_connection_manager=AgentWorkerLifecycleTransportV2(),
                graph_runtime_factory=agent_worker_graph_runtime_factory_v2(config.tenant_id),
                redis_runtime_factory=agent_worker_redis_runtime_factory_v2,
                sandbox_runtime_factory=agent_worker_sandbox_runtime_factory_v2,
                workspace_core_runtime_factory=agent_worker_workspace_core_runtime_factory_v2,
            ),
            archive_loader=load_agent_generation_archives_v2,
        )
        from src.infrastructure.agent.actor.operation_database import admit_agent_turn_v2

        try:
            async with admit_agent_turn_v2(
                admission,
                descriptor_payload=request.plugin_generation,
                distribution_payload=request.plugin_distribution,
                operation_id=f"local-subprocess-turn:{request.message_id}",
                scope=ScopeV2(
                    kind=ScopeKindV2.SESSION,
                    tenant_id=config.tenant_id,
                    project_id=config.project_id,
                    session_id=request.conversation_id,
                ),
                services={
                    OPERATION_IDENTITY_SERVICE_V2: {
                        "tenant_id": config.tenant_id,
                        "project_id": config.project_id,
                        "user_id": request.user_id,
                    },
                    OPERATION_METADATA_SERVICE_V2: {
                        "kind": "local-subprocess-agent-turn",
                        "conversation_id": request.conversation_id,
                        "message_id": request.message_id,
                    },
                },
            ) as operation:
                from src.application.services.wasm_operation_authority_v2 import (
                    prepare_agent_wasm_tools_v2,
                )

                await prepare_agent_wasm_tools_v2(operation)
                await bootstrapper._ensure_local_runtime_bootstrapped()
                initialized = await agent.initialize()
                if not initialized:
                    raise RuntimeV2Error(
                        "agent_initialization_failed",
                        "agent initialization failed for the admitted plugin generation",
                    )
                result = await execute_project_chat(agent, request, abort_signal=None)
        finally:
            await admission.close()
        if result.is_error:
            logger.warning(
                "Local chat subprocess completed with error: conversation=%s error=%s",
                request.conversation_id,
                result.error_message,
            )
            return 1
        return 0
    except Exception as exc:
        logger.exception(
            "Local chat subprocess crashed: conversation=%s error=%s",
            request.conversation_id,
            exc,
        )
        try:
            from src.infrastructure.agent.actor.execution import _publish_error_event

            await _publish_error_event(
                conversation_id=request.conversation_id,
                message_id=request.message_id,
                error_message=f"Agent subprocess crashed: {exc}",
                correlation_id=request.correlation_id,
            )
        except Exception:
            logger.warning("Failed to publish local chat subprocess crash", exc_info=True)
        return 1


def _load_payload(request_file: Path) -> dict[str, Any]:
    with request_file.open("r", encoding="utf-8") as fp:
        payload = json.load(fp)
    if not isinstance(payload, dict):
        raise ValueError("Local chat request payload must be an object")
    if not isinstance(payload.get("config"), dict):
        raise ValueError("Local chat request payload missing config")
    if not isinstance(payload.get("request"), dict):
        raise ValueError("Local chat request payload missing request")
    return payload


def _agent_config_from_actor_config(config: ProjectAgentActorConfig) -> ProjectAgentConfig:
    from plugins.business.agent.engine.react.project_react_agent import ProjectAgentConfig

    return ProjectAgentConfig(
        tenant_id=config.tenant_id,
        project_id=config.project_id,
        agent_mode=config.agent_mode,
        model=config.model,
        api_key=config.api_key,
        base_url=config.base_url,
        temperature=config.temperature,
        max_tokens=config.max_tokens,
        max_steps=config.max_steps,
        persistent=False,
        idle_timeout_seconds=config.idle_timeout_seconds,
        max_concurrent_chats=config.max_concurrent_chats,
        mcp_tools_ttl_seconds=config.mcp_tools_ttl_seconds,
        enable_skills=config.enable_skills,
        enable_subagents=config.enable_subagents,
    )


def _attach_plan_repository(agent: ProjectReActAgent) -> None:
    try:
        from src.infrastructure.adapters.primary.web.startup.container import get_app_container

        container = get_app_container()
        if container is not None:
            agent_container = getattr(container, "_agent", None)
            plan_repository_factory = getattr(agent_container, "plan_repository", None)
            if callable(plan_repository_factory):
                agent._plan_repo = plan_repository_factory()
    except Exception:
        logger.debug("Plan repository unavailable for local subprocess", exc_info=True)


def main() -> int:
    logging.basicConfig(level=logging.INFO)
    parser = argparse.ArgumentParser()
    parser.add_argument("request_file")
    args = parser.parse_args()
    return asyncio.run(_run(Path(args.request_file)))


if __name__ == "__main__":
    exit_code = 1
    try:
        exit_code = main()
    except SystemExit as exc:
        exit_code = exc.code if isinstance(exc.code, int) else 1
    finally:
        _shutdown_local_worker_telemetry()
        sys.stdout.flush()
        sys.stderr.flush()
        os._exit(exit_code)
