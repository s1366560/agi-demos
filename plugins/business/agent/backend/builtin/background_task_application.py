"""Package-owned application seam for background task reads."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any, Protocol, runtime_checkable

from plugins.business.automation.workflow.tasks import BackgroundTask, TaskManager
from src.infrastructure.plugins.v2.background_task_provider import (
    BACKGROUND_TASK_ACCESS_PROVIDER_INJECT_V2,
    BACKGROUND_TASK_MANAGER_INJECT_V2,
    BackgroundTaskAccessFactoryProtocolV2,
    BackgroundTaskAccessProtocolV2,
    BackgroundTaskManagerRuntimeV2,
)
from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

BACKGROUND_TASK_APPLICATION_MODULE_V2 = "builtin://memstack/application/background-task-services"
BACKGROUND_TASK_APPLICATION_SERVICE_V2 = "service:application.background-task-services"


@dataclass(frozen=True, kw_only=True)
class BackgroundTaskPageV2:
    """Immutable application result returned after identity filtering and limiting."""

    tasks: tuple[Mapping[str, Any], ...]
    total: int


@dataclass(frozen=True, kw_only=True)
class BackgroundTaskApplicationServicesV2:
    """Identity-scoped background task operations for one request."""

    manager: TaskManager
    access: BackgroundTaskAccessProtocolV2

    async def list_tasks(
        self,
        *,
        user_id: str,
        is_superuser: bool,
        status: str | None,
        limit: int,
    ) -> BackgroundTaskPageV2:
        project_ids = await self.access.accessible_project_ids(
            user_id=user_id,
            is_superuser=is_superuser,
        )
        visible = [
            task
            for task in self.manager.tasks.values()
            if _task_is_accessible_v2(
                task,
                user_id=user_id,
                project_ids=project_ids,
            )
        ]
        if status:
            visible = [task for task in visible if task.status.value == status]
        visible.sort(key=lambda task: task.created_at, reverse=True)
        return BackgroundTaskPageV2(
            tasks=tuple(task.to_dict() for task in visible[:limit]),
            total=len(visible),
        )


def _task_is_accessible_v2(
    task: BackgroundTask,
    *,
    user_id: str,
    project_ids: set[str] | None,
) -> bool:
    if project_ids is None:
        return True
    if isinstance(task.owner_user_id, str) and task.owner_user_id == user_id:
        return True
    return isinstance(task.project_id, str) and task.project_id in project_ids


@runtime_checkable
class BackgroundTaskApplicationResolverProtocolV2(Protocol):
    """Resolve operation-owned task services through declared aliases only."""

    def resolve(self, operation: OperationContextV2) -> BackgroundTaskApplicationServicesV2: ...


@dataclass(frozen=True, kw_only=True)
class BackgroundTaskApplicationResolverV2:
    """Combine shared runtime state with operation-owned persistence access."""

    manager_runtime: BackgroundTaskManagerRuntimeV2
    access_provider: BackgroundTaskAccessFactoryProtocolV2

    def resolve(self, operation: OperationContextV2) -> BackgroundTaskApplicationServicesV2:
        return BackgroundTaskApplicationServicesV2(
            manager=self.manager_runtime.manager,
            access=self.access_provider.build(operation),
        )


def _apply_background_task_application_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    if config.get("strategy") != "operation-scoped-provider":
        raise ValueError(
            "background task application resolver requires strategy operation-scoped-provider"
        )
    manager_runtime = context.require(BACKGROUND_TASK_MANAGER_INJECT_V2)
    if not isinstance(manager_runtime, BackgroundTaskManagerRuntimeV2):
        raise RuntimeV2Error(
            "invalid_background_task_manager",
            "background task manager inject has an invalid implementation",
        )
    access_provider = context.require(BACKGROUND_TASK_ACCESS_PROVIDER_INJECT_V2)
    if not isinstance(access_provider, BackgroundTaskAccessFactoryProtocolV2):
        raise RuntimeV2Error(
            "invalid_background_task_access_provider",
            "background task access provider inject has an invalid implementation",
        )
    _ = context.provide(
        BACKGROUND_TASK_APPLICATION_SERVICE_V2,
        BackgroundTaskApplicationResolverV2(
            manager_runtime=manager_runtime,
            access_provider=access_provider,
        ),
        label="background-task-application",
    )


def background_task_application_definition_v2() -> PluginDefinitionV2:
    """Return the background task application Consumer."""
    return PluginDefinitionV2(
        module_ref=BACKGROUND_TASK_APPLICATION_MODULE_V2,
        contract_digest=generated_contract_digest_v2(BACKGROUND_TASK_APPLICATION_MODULE_V2),
        apply=_apply_background_task_application_v2,
    )


__all__ = [
    "BACKGROUND_TASK_APPLICATION_MODULE_V2",
    "BACKGROUND_TASK_APPLICATION_SERVICE_V2",
    "BackgroundTaskApplicationResolverProtocolV2",
    "BackgroundTaskApplicationResolverV2",
    "BackgroundTaskApplicationServicesV2",
    "BackgroundTaskPageV2",
    "background_task_application_definition_v2",
]
