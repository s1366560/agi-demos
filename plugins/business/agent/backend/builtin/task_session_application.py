"""Package-owned application seam for cloud task-session creation."""

from __future__ import annotations

import hashlib
import json
import uuid
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any, Literal, Protocol, runtime_checkable

from src.infrastructure.plugins.v2.runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)
from src.infrastructure.plugins.v2.task_session_provider import (
    TASK_SESSION_REPOSITORIES_INJECT_V2,
    TaskSessionJournalV2,
    TaskSessionRepositoriesV2,
    TaskSessionRepositoryFactoryProtocolV2,
)
from src.infrastructure.workspace_core.client import (
    WorkspaceCoreClientError,
    WorkspaceCoreConflictError,
    WorkspaceCoreForbiddenError,
    WorkspaceCoreNotFoundError,
    WorkspaceCoreTaskSessionRequest,
    WorkspaceCoreTaskSessionResponse,
)

TASK_SESSION_APPLICATION_MODULE_V2 = "builtin://memstack/application/task-session-services"
TASK_SESSION_APPLICATION_SERVICE_V2 = "service:application.task-session-services"

_TASK_SESSION_NAMESPACE_V2 = uuid.UUID("f583658d-976f-4589-a385-750a3b0b8e74")


class TaskSessionApplicationErrorV2(RuntimeError):
    """Base failure for the task-session application seam."""


class TaskSessionIdempotencyConflictV2(TaskSessionApplicationErrorV2):
    """The idempotency key was reused with a different payload or workspace."""


class TaskSessionProjectNotFoundV2(TaskSessionApplicationErrorV2):
    """The requested project does not exist inside the path tenant."""


class TaskSessionProjectAccessDeniedV2(TaskSessionApplicationErrorV2):
    """The authenticated identity is not a member of the requested project."""


class TaskSessionWorkspaceInvalidV2(TaskSessionApplicationErrorV2):
    """The requested workspace cannot carry a stable workspace identity."""


class TaskSessionWorkspaceAccessRequiredV2(TaskSessionApplicationErrorV2):
    """Workspace Core rejected the caller's workspace authority."""


class TaskSessionWorkspaceNotFoundV2(TaskSessionApplicationErrorV2):
    """Workspace Core could not find the requested workspace."""


class TaskSessionWorkspaceUnavailableV2(TaskSessionApplicationErrorV2):
    """Workspace Core is unavailable or violated its private contract."""


class TaskSessionSagaUnavailableV2(TaskSessionApplicationErrorV2):
    """The platform-side conversation saga could not be committed."""


@dataclass(frozen=True, kw_only=True)
class TaskSessionCommandV2:
    """Validated task-session request projected away from HTTP schemas."""

    tenant_id: str
    project_id: str
    actor_id: str
    actor_email: str
    actor_is_superuser: bool
    idempotency_key: str
    workspace: Mapping[str, Any]
    conversation_title: str
    capability_mode: Literal["work", "code"]
    initial_message_content: str
    context_items: tuple[Mapping[str, Any], ...]
    workspace_policy: Mapping[str, Any] | None
    payload: Mapping[str, Any]


@dataclass(frozen=True, kw_only=True)
class TaskSessionCreatedV2:
    """Application result projected onto the existing public response shape."""

    replayed: bool
    workspace: Mapping[str, Any]
    conversation: Mapping[str, Any]
    initial_message: Mapping[str, Any]
    policy: Mapping[str, Any] | None
    capability_version: str


@runtime_checkable
class TaskSessionCoreClientProtocolV2(Protocol):
    """Private Workspace Core command surface owned by the host runtime."""

    async def create_task_session(
        self,
        *,
        tenant_id: str,
        project_id: str,
        user_id: str,
        user_email: str,
        idempotency_key: str,
        request: WorkspaceCoreTaskSessionRequest,
        project_membership_role: str | None = None,
    ) -> WorkspaceCoreTaskSessionResponse: ...


@runtime_checkable
class TaskSessionCoreClientFactoryProtocolV2(Protocol):
    """Resolve the request-owned Workspace Core client after authorization."""

    def __call__(self) -> TaskSessionCoreClientProtocolV2: ...


@dataclass(frozen=True, kw_only=True)
class TaskSessionApplicationServicesV2:
    """Orchestrate one Core-owned atomic task-session creation."""

    repositories: TaskSessionRepositoriesV2

    async def create(
        self,
        command: TaskSessionCommandV2,
        *,
        core_client_factory: TaskSessionCoreClientFactoryProtocolV2,
    ) -> TaskSessionCreatedV2:
        project_membership_role = await self.repositories.project_access.require_project_role(
            project_id=command.project_id,
            tenant_id=command.tenant_id,
            user_id=command.actor_id,
            is_superuser=command.actor_is_superuser,
        )
        core_client = core_client_factory()
        payload_hash = _payload_hash(command.payload)
        conversation_id = _stable_id(
            "conversation",
            tenant_id=command.tenant_id,
            project_id=command.project_id,
            actor_id=command.actor_id,
            idempotency_key=command.idempotency_key,
        )
        message_id = _stable_id(
            "message",
            tenant_id=command.tenant_id,
            project_id=command.project_id,
            actor_id=command.actor_id,
            idempotency_key=command.idempotency_key,
        )
        workspace = dict(command.workspace)
        if workspace.get("kind") == "create":
            workspace["workspace_id"] = _stable_id(
                "workspace",
                tenant_id=command.tenant_id,
                project_id=command.project_id,
                actor_id=command.actor_id,
                idempotency_key=command.idempotency_key,
            )
        expected_workspace_id = workspace.get("workspace_id")
        if not isinstance(expected_workspace_id, str):
            raise TaskSessionWorkspaceInvalidV2()
        journal = await self.repositories.sagas.reserve(
            journal_id=_stable_id(
                "journal",
                tenant_id=command.tenant_id,
                project_id=command.project_id,
                actor_id=command.actor_id,
                idempotency_key=command.idempotency_key,
            ),
            tenant_id=command.tenant_id,
            project_id=command.project_id,
            actor_user_id=command.actor_id,
            idempotency_key=command.idempotency_key,
            payload_hash=payload_hash,
            workspace_id=expected_workspace_id,
        )
        _validate_journal(
            command,
            journal,
            payload_hash=payload_hash,
            workspace_id=expected_workspace_id,
        )
        core_request = WorkspaceCoreTaskSessionRequest(
            workspace=workspace,
            conversation_id=conversation_id,
            initial_message={
                "message_id": message_id,
                "content": command.initial_message_content.strip(),
                "context_items": [dict(item) for item in command.context_items],
            },
            workspace_policy=(
                dict(command.workspace_policy)
                if command.workspace_policy is not None
                else None
            ),
            capability_mode=command.capability_mode,
        )
        core_response = await _create_core_task_session(
            core_client,
            tenant_id=command.tenant_id,
            project_id=command.project_id,
            user_id=command.actor_id,
            user_email=command.actor_email,
            idempotency_key=command.idempotency_key,
            request=core_request,
            project_membership_role=project_membership_role,
        )
        workspace_id = _validate_core_response(
            core_response,
            tenant_id=command.tenant_id,
            project_id=command.project_id,
            conversation_id=conversation_id,
            message_id=message_id,
        )
        _validate_journal(
            command,
            journal,
            payload_hash=payload_hash,
            workspace_id=workspace_id,
        )
        await self.repositories.sagas.record_core_commit(
            journal_id=journal.id,
            workspace_id=workspace_id,
            message_id=message_id,
            receipt_id=core_response.receipt_id,
            response_json=core_response.model_dump(mode="json"),
        )
        conversation = await self.repositories.sagas.complete(
            journal=journal,
            conversation_id=conversation_id,
            title=command.conversation_title,
            capability_mode=command.capability_mode,
            payload_hash=payload_hash,
            receipt_id=core_response.receipt_id,
            message_id=message_id,
        )
        return TaskSessionCreatedV2(
            replayed=core_response.replayed,
            workspace=core_response.workspace,
            conversation=conversation,
            initial_message=core_response.initial_message,
            policy=core_response.policy,
            capability_version=core_response.capability_version,
        )


async def _create_core_task_session(
    core_client: TaskSessionCoreClientProtocolV2,
    *,
    tenant_id: str,
    project_id: str,
    user_id: str,
    user_email: str,
    idempotency_key: str,
    request: WorkspaceCoreTaskSessionRequest,
    project_membership_role: str | None,
) -> WorkspaceCoreTaskSessionResponse:
    try:
        return await core_client.create_task_session(
            tenant_id=tenant_id,
            project_id=project_id,
            user_id=user_id,
            user_email=user_email,
            idempotency_key=idempotency_key,
            request=request,
            project_membership_role=project_membership_role,
        )
    except WorkspaceCoreConflictError as exc:
        raise TaskSessionIdempotencyConflictV2() from exc
    except WorkspaceCoreForbiddenError as exc:
        raise TaskSessionWorkspaceAccessRequiredV2() from exc
    except WorkspaceCoreNotFoundError as exc:
        raise TaskSessionWorkspaceNotFoundV2() from exc
    except WorkspaceCoreClientError as exc:
        raise TaskSessionWorkspaceUnavailableV2() from exc


def _validate_journal(
    command: TaskSessionCommandV2,
    journal: TaskSessionJournalV2,
    *,
    payload_hash: str,
    workspace_id: str,
) -> None:
    if (
        journal.tenant_id != command.tenant_id
        or journal.project_id != command.project_id
        or journal.actor_user_id != command.actor_id
        or journal.idempotency_key != command.idempotency_key
        or journal.payload_hash != payload_hash
        or journal.workspace_id != workspace_id
    ):
        raise TaskSessionIdempotencyConflictV2()


def _validate_core_response(
    response: WorkspaceCoreTaskSessionResponse,
    *,
    tenant_id: str,
    project_id: str,
    conversation_id: str,
    message_id: str,
) -> str:
    workspace_id = response.workspace.get("id")
    initial_metadata = response.initial_message.get("metadata")
    if (
        not isinstance(workspace_id, str)
        or response.workspace.get("tenant_id") != tenant_id
        or response.workspace.get("project_id") != project_id
        or response.initial_message.get("id") != message_id
        or response.initial_message.get("workspace_id") != workspace_id
        or not isinstance(initial_metadata, dict)
        or initial_metadata.get("conversation_id") != conversation_id
    ):
        raise TaskSessionWorkspaceUnavailableV2()
    return workspace_id


def _stable_id(
    kind: str,
    *,
    tenant_id: str,
    project_id: str,
    actor_id: str,
    idempotency_key: str,
) -> str:
    identity = ":".join((kind, tenant_id, project_id, actor_id, idempotency_key))
    return str(uuid.uuid5(_TASK_SESSION_NAMESPACE_V2, identity))


def _payload_hash(payload: Mapping[str, Any]) -> str:
    encoded = json.dumps(
        dict(payload),
        sort_keys=True,
        separators=(",", ":"),
    ).encode()
    return hashlib.sha256(encoded).hexdigest()


@runtime_checkable
class TaskSessionApplicationResolverProtocolV2(Protocol):
    """Resolve the operation-owned task-session application services."""

    def resolve(self, operation: OperationContextV2) -> TaskSessionApplicationServicesV2: ...


@dataclass(frozen=True, kw_only=True)
class TaskSessionApplicationResolverV2:
    """Combine the application Consumer with a declared persistence Provider."""

    repositories: TaskSessionRepositoryFactoryProtocolV2

    def resolve(self, operation: OperationContextV2) -> TaskSessionApplicationServicesV2:
        return TaskSessionApplicationServicesV2(
            repositories=self.repositories.build(operation),
        )


def _apply_task_session_application_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    if config.get("strategy") != "operation-scoped-provider":
        raise ValueError(
            "task-session application resolver requires strategy operation-scoped-provider"
        )
    repositories = context.require(TASK_SESSION_REPOSITORIES_INJECT_V2)
    if not isinstance(repositories, TaskSessionRepositoryFactoryProtocolV2):
        raise RuntimeV2Error(
            "invalid_task_session_repository_provider",
            "task-session repository Provider has an invalid implementation",
        )
    _ = context.provide(
        TASK_SESSION_APPLICATION_SERVICE_V2,
        TaskSessionApplicationResolverV2(repositories=repositories),
        label="task-session-application",
    )


def task_session_application_definition_v2() -> PluginDefinitionV2:
    """Return the task-session application Consumer."""
    return PluginDefinitionV2(
        module_ref=TASK_SESSION_APPLICATION_MODULE_V2,
        contract_digest=generated_contract_digest_v2(TASK_SESSION_APPLICATION_MODULE_V2),
        apply=_apply_task_session_application_v2,
    )


__all__ = [
    "TASK_SESSION_APPLICATION_MODULE_V2",
    "TASK_SESSION_APPLICATION_SERVICE_V2",
    "TaskSessionApplicationErrorV2",
    "TaskSessionApplicationResolverProtocolV2",
    "TaskSessionApplicationResolverV2",
    "TaskSessionApplicationServicesV2",
    "TaskSessionCommandV2",
    "TaskSessionCoreClientFactoryProtocolV2",
    "TaskSessionCoreClientProtocolV2",
    "TaskSessionCreatedV2",
    "TaskSessionIdempotencyConflictV2",
    "TaskSessionProjectAccessDeniedV2",
    "TaskSessionProjectNotFoundV2",
    "TaskSessionSagaUnavailableV2",
    "TaskSessionWorkspaceAccessRequiredV2",
    "TaskSessionWorkspaceInvalidV2",
    "TaskSessionWorkspaceNotFoundV2",
    "TaskSessionWorkspaceUnavailableV2",
    "task_session_application_definition_v2",
]
