"""Generation-owned persistence and authorization seam for cloud task sessions."""

from __future__ import annotations

from collections.abc import Mapping
from dataclasses import dataclass
from datetime import UTC, datetime
from typing import Any, NoReturn, Protocol, cast, runtime_checkable

from sqlalchemy import select
from sqlalchemy.exc import IntegrityError
from sqlalchemy.ext.asyncio import AsyncSession

from src.infrastructure.adapters.secondary.common.base_repository import (
    refresh_select_statement,
)
from src.infrastructure.adapters.secondary.persistence.models import (
    Conversation,
    Project,
    TaskSessionCreationReceiptModel,
    UserProject,
)

from .runtime import (
    ContextV2,
    OperationContextV2,
    PluginDefinitionV2,
    RuntimeV2Error,
    generated_contract_digest_v2,
)

TASK_SESSION_PROVIDER_MODULE_V2 = "builtin://memstack/persistence/task-session-provider"
TASK_SESSION_PROVIDER_SERVICE_V2 = "service:persistence.task-session-provider"
TASK_SESSION_REPOSITORIES_INJECT_V2 = "repositories"
_OPERATION_DB_SESSION_SERVICE_V2 = "service:operation.db-session"


@dataclass(frozen=True, kw_only=True)
class TaskSessionJournalV2:
    """Immutable view of one platform saga journal row."""

    id: str
    tenant_id: str
    project_id: str
    actor_user_id: str
    idempotency_key: str
    payload_hash: str
    workspace_id: str
    conversation_id: str | None
    core_receipt_id: str | None
    status: str


@runtime_checkable
class TaskSessionProjectAccessProtocolV2(Protocol):
    """Authorize one project membership through the operation-owned SQL session."""

    async def require_project_role(
        self,
        *,
        project_id: str,
        tenant_id: str,
        user_id: str,
        is_superuser: bool,
    ) -> str | None: ...


@runtime_checkable
class TaskSessionSagaRepositoryProtocolV2(Protocol):
    """Persist the Core-owned task-session saga under one operation session."""

    async def reserve(
        self,
        *,
        journal_id: str,
        tenant_id: str,
        project_id: str,
        actor_user_id: str,
        idempotency_key: str,
        payload_hash: str,
        workspace_id: str,
    ) -> TaskSessionJournalV2: ...

    async def record_core_commit(
        self,
        *,
        journal_id: str,
        workspace_id: str,
        message_id: str,
        receipt_id: str,
        response_json: Mapping[str, Any],
    ) -> None: ...

    async def complete(
        self,
        *,
        journal: TaskSessionJournalV2,
        conversation_id: str,
        title: str,
        capability_mode: str,
        payload_hash: str,
        receipt_id: str,
        message_id: str,
    ) -> Mapping[str, Any]: ...


@dataclass(frozen=True, kw_only=True)
class TaskSessionRepositoriesV2:
    """Operation-owned persistence ports used by task-session creation."""

    project_access: TaskSessionProjectAccessProtocolV2
    sagas: TaskSessionSagaRepositoryProtocolV2


@dataclass(frozen=True, kw_only=True)
class SqlTaskSessionProjectAccessV2:
    """Authorize exact project membership through the operation-owned SQL session."""

    db: AsyncSession

    async def require_project_role(
        self,
        *,
        project_id: str,
        tenant_id: str,
        user_id: str,
        is_superuser: bool,
    ) -> str | None:
        project = (
            await self.db.execute(
                refresh_select_statement(
                    select(Project.id).where(
                        Project.id == project_id,
                        Project.tenant_id == tenant_id,
                    )
                )
            )
        ).scalar_one_or_none()
        if project is None:
            _raise_project_not_found_v2()
        if is_superuser:
            return None
        role = (
            await self.db.execute(
                refresh_select_statement(
                    select(UserProject.role).where(
                        UserProject.project_id == project_id,
                        UserProject.user_id == user_id,
                    )
                )
            )
        ).scalar_one_or_none()
        if role is None:
            _raise_project_access_denied_v2()
        return str(role)


@dataclass(frozen=True, kw_only=True)
class SqlTaskSessionSagaRepositoryV2:
    """SQL saga journal and conversation persistence bound to one session."""

    db: AsyncSession

    async def reserve(
        self,
        *,
        journal_id: str,
        tenant_id: str,
        project_id: str,
        actor_user_id: str,
        idempotency_key: str,
        payload_hash: str,
        workspace_id: str,
    ) -> TaskSessionJournalV2:
        journal = await _load_saga_journal(
            self.db,
            tenant_id=tenant_id,
            project_id=project_id,
            actor_id=actor_user_id,
            idempotency_key=idempotency_key,
        )
        if journal is None:
            journal = TaskSessionCreationReceiptModel(
                id=journal_id,
                actor_user_id=actor_user_id,
                tenant_id=tenant_id,
                project_id=project_id,
                idempotency_key=idempotency_key,
                payload_hash=payload_hash,
                workspace_id=workspace_id,
                status="pending",
                response_json={},
            )
            self.db.add(journal)
            try:
                await self.db.commit()
            except IntegrityError:
                await self.db.rollback()
                journal = await _load_saga_journal(
                    self.db,
                    tenant_id=tenant_id,
                    project_id=project_id,
                    actor_id=actor_user_id,
                    idempotency_key=idempotency_key,
                )
                if journal is None:
                    raise _saga_unavailable_v2() from None
        return _journal_view(journal)

    async def record_core_commit(
        self,
        *,
        journal_id: str,
        workspace_id: str,
        message_id: str,
        receipt_id: str,
        response_json: Mapping[str, Any],
    ) -> None:
        journal = await _require_journal(self.db, journal_id)
        journal.workspace_id = workspace_id
        journal.initial_message_id = message_id
        journal.core_receipt_id = receipt_id
        journal.status = "core_committed"
        journal.last_error = None
        journal.response_json = dict(response_json)
        try:
            await self.db.commit()
        except Exception as exc:
            await self.db.rollback()
            raise _saga_unavailable_v2() from exc

    async def complete(
        self,
        *,
        journal: TaskSessionJournalV2,
        conversation_id: str,
        title: str,
        capability_mode: str,
        payload_hash: str,
        receipt_id: str,
        message_id: str,
    ) -> Mapping[str, Any]:
        persisted = await _require_journal(self.db, journal.id)
        conversation = await _complete_platform_saga(
            self.db,
            journal=persisted,
            conversation_id=conversation_id,
            title=title,
            capability_mode=capability_mode,
            payload_hash=payload_hash,
            receipt_id=receipt_id,
            message_id=message_id,
        )
        return _conversation_json(conversation)


@runtime_checkable
class TaskSessionRepositoryFactoryProtocolV2(Protocol):
    """Build operation scoped repositories without exposing SQL implementations."""

    def build(self, operation: OperationContextV2) -> TaskSessionRepositoriesV2: ...


@dataclass(frozen=True, kw_only=True)
class SqlTaskSessionRepositoryFactoryV2:
    """Create SQL adapters bound to the operation-owned AsyncSession."""

    strategy: str

    def build(self, operation: OperationContextV2) -> TaskSessionRepositoriesV2:
        db = operation.require(_OPERATION_DB_SESSION_SERVICE_V2)
        if not isinstance(db, AsyncSession):
            raise RuntimeV2Error(
                "invalid_operation_db_session",
                "task-session services require an AsyncSession operation service",
            )
        return TaskSessionRepositoriesV2(
            project_access=SqlTaskSessionProjectAccessV2(db=db),
            sagas=SqlTaskSessionSagaRepositoryV2(db=db),
        )


def _apply_task_session_repository_provider_v2(
    context: ContextV2,
    config: Mapping[str, Any],
) -> None:
    strategy = config.get("strategy")
    if strategy != "request-async-session":
        raise ValueError("task-session provider requires strategy request-async-session")
    _ = context.provide(
        TASK_SESSION_PROVIDER_SERVICE_V2,
        SqlTaskSessionRepositoryFactoryV2(strategy=strategy),
        label="task-session-provider",
    )


def task_session_repository_provider_definition_v2() -> PluginDefinitionV2:
    """Return the task-session persistence Provider definition."""
    return PluginDefinitionV2(
        module_ref=TASK_SESSION_PROVIDER_MODULE_V2,
        contract_digest=generated_contract_digest_v2(TASK_SESSION_PROVIDER_MODULE_V2),
        apply=_apply_task_session_repository_provider_v2,
    )


async def _load_conversation(db: AsyncSession, conversation_id: str) -> Conversation | None:
    result = await db.execute(
        refresh_select_statement(select(Conversation).where(Conversation.id == conversation_id))
    )
    return result.scalar_one_or_none()


async def _load_saga_journal(
    db: AsyncSession,
    *,
    tenant_id: str,
    project_id: str,
    actor_id: str,
    idempotency_key: str,
) -> TaskSessionCreationReceiptModel | None:
    result = await db.execute(
        refresh_select_statement(
            select(TaskSessionCreationReceiptModel).where(
                TaskSessionCreationReceiptModel.actor_user_id == actor_id,
                TaskSessionCreationReceiptModel.tenant_id == tenant_id,
                TaskSessionCreationReceiptModel.project_id == project_id,
                TaskSessionCreationReceiptModel.idempotency_key == idempotency_key,
            )
        )
    )
    return result.scalar_one_or_none()


async def _require_journal(
    db: AsyncSession,
    journal_id: str,
) -> TaskSessionCreationReceiptModel:
    result = await db.execute(
        refresh_select_statement(
            select(TaskSessionCreationReceiptModel).where(
                TaskSessionCreationReceiptModel.id == journal_id
            )
        )
    )
    journal = cast("TaskSessionCreationReceiptModel | None", result.scalar_one_or_none())
    if journal is None:
        raise _saga_unavailable_v2()
    return journal


async def _complete_platform_saga(
    db: AsyncSession,
    *,
    journal: TaskSessionCreationReceiptModel,
    conversation_id: str,
    title: str,
    capability_mode: str,
    payload_hash: str,
    receipt_id: str,
    message_id: str,
) -> Conversation:
    tenant_id = journal.tenant_id
    project_id = journal.project_id
    actor_id = journal.actor_user_id
    workspace_id = journal.workspace_id
    idempotency_key = journal.idempotency_key
    conversation = await _load_conversation(db, conversation_id)
    if conversation is None:
        conversation = _new_conversation(
            conversation_id=conversation_id,
            tenant_id=tenant_id,
            project_id=project_id,
            actor_id=actor_id,
            title=title,
            capability_mode=capability_mode,
            workspace_id=workspace_id,
            receipt_id=receipt_id,
            message_id=message_id,
            payload_hash=payload_hash,
            idempotency_key=idempotency_key,
        )
        db.add(conversation)
    _validate_conversation_saga(
        conversation,
        tenant_id=tenant_id,
        project_id=project_id,
        actor_id=actor_id,
        workspace_id=workspace_id,
        payload_hash=payload_hash,
        receipt_id=receipt_id,
    )
    journal.conversation_id = conversation_id
    journal.status = "completed"
    journal.last_error = None
    try:
        await db.commit()
    except IntegrityError as exc:
        await db.rollback()
        persisted = await _load_conversation(db, conversation_id)
        if persisted is None:
            raise _saga_unavailable_v2() from exc
        _validate_conversation_saga(
            persisted,
            tenant_id=tenant_id,
            project_id=project_id,
            actor_id=actor_id,
            workspace_id=workspace_id,
            payload_hash=payload_hash,
            receipt_id=receipt_id,
        )
        persisted_journal = await _load_saga_journal(
            db,
            tenant_id=tenant_id,
            project_id=project_id,
            actor_id=actor_id,
            idempotency_key=idempotency_key,
        )
        if persisted_journal is None:
            raise _saga_unavailable_v2() from exc
        _validate_saga_journal(
            persisted_journal,
            tenant_id=tenant_id,
            project_id=project_id,
            actor_id=actor_id,
            idempotency_key=idempotency_key,
            payload_hash=payload_hash,
            workspace_id=workspace_id,
        )
        persisted_journal.conversation_id = conversation_id
        persisted_journal.status = "completed"
        persisted_journal.last_error = None
        try:
            await db.commit()
        except Exception as journal_exc:
            await db.rollback()
            raise _saga_unavailable_v2() from journal_exc
        conversation = persisted
    except Exception as exc:
        await db.rollback()
        raise _saga_unavailable_v2() from exc
    return conversation


def _new_conversation(
    *,
    conversation_id: str,
    tenant_id: str,
    project_id: str,
    actor_id: str,
    title: str,
    capability_mode: str,
    workspace_id: str,
    receipt_id: str,
    message_id: str,
    payload_hash: str,
    idempotency_key: str,
) -> Conversation:
    now = datetime.now(UTC)
    return Conversation(
        id=conversation_id,
        project_id=project_id,
        tenant_id=tenant_id,
        user_id=actor_id,
        title=title,
        status="active",
        agent_config={
            "selected_agent_id": "builtin:all-access",
            "capability_mode": capability_mode,
        },
        meta={
            "source": "task_session",
            "task_session_saga": {
                "status": "committed",
                "receipt_id": receipt_id,
                "payload_hash": payload_hash,
                "idempotency_key": idempotency_key,
                "initial_message_id": message_id,
            },
        },
        message_count=1,
        current_mode="plan",
        conversation_mode="workspace",
        workspace_id=workspace_id,
        created_at=now,
        updated_at=now,
    )


def _validate_saga_journal(
    journal: TaskSessionCreationReceiptModel,
    *,
    tenant_id: str,
    project_id: str,
    actor_id: str,
    idempotency_key: str,
    payload_hash: str,
    workspace_id: str,
) -> None:
    if (
        journal.tenant_id != tenant_id
        or journal.project_id != project_id
        or journal.actor_user_id != actor_id
        or journal.idempotency_key != idempotency_key
        or journal.payload_hash != payload_hash
        or journal.workspace_id != workspace_id
    ):
        _raise_idempotency_conflict_v2()


def _validate_conversation_saga(
    conversation: Conversation,
    *,
    tenant_id: str,
    project_id: str,
    actor_id: str,
    workspace_id: str,
    payload_hash: str,
    receipt_id: str,
) -> None:
    saga = (
        conversation.meta.get("task_session_saga") if isinstance(conversation.meta, dict) else None
    )
    if (
        conversation.tenant_id != tenant_id
        or conversation.project_id != project_id
        or conversation.user_id != actor_id
        or conversation.workspace_id != workspace_id
        or not isinstance(saga, dict)
        or saga.get("status") != "committed"
        or saga.get("payload_hash") != payload_hash
        or saga.get("receipt_id") != receipt_id
    ):
        _raise_idempotency_conflict_v2()


def _conversation_json(conversation: Conversation) -> dict[str, Any]:
    return {
        "id": conversation.id,
        "tenant_id": conversation.tenant_id,
        "project_id": conversation.project_id,
        "user_id": conversation.user_id,
        "title": conversation.title,
        "status": conversation.status,
        "message_count": conversation.message_count,
        "created_at": conversation.created_at.isoformat(),
        "updated_at": conversation.updated_at.isoformat() if conversation.updated_at else None,
        "summary": conversation.summary,
        "agent_config": conversation.agent_config,
        "metadata": conversation.meta,
        "conversation_mode": conversation.conversation_mode,
        "current_mode": conversation.current_mode,
        "workspace_id": conversation.workspace_id,
        "linked_workspace_task_id": conversation.linked_workspace_task_id,
        "participant_agents": conversation.participant_agents,
        "coordinator_agent_id": conversation.coordinator_agent_id,
        "focused_agent_id": conversation.focused_agent_id,
    }


def _journal_view(journal: TaskSessionCreationReceiptModel) -> TaskSessionJournalV2:
    return TaskSessionJournalV2(
        id=journal.id,
        tenant_id=journal.tenant_id,
        project_id=journal.project_id,
        actor_user_id=journal.actor_user_id,
        idempotency_key=journal.idempotency_key,
        payload_hash=journal.payload_hash,
        workspace_id=journal.workspace_id,
        conversation_id=journal.conversation_id,
        core_receipt_id=journal.core_receipt_id,
        status=journal.status,
    )


def _raise_project_not_found_v2() -> NoReturn:
    from plugins.business.agent.backend.builtin.task_session_application import (
        TaskSessionProjectNotFoundV2,
    )

    raise TaskSessionProjectNotFoundV2()


def _raise_project_access_denied_v2() -> NoReturn:
    from plugins.business.agent.backend.builtin.task_session_application import (
        TaskSessionProjectAccessDeniedV2,
    )

    raise TaskSessionProjectAccessDeniedV2()


def _raise_idempotency_conflict_v2() -> NoReturn:
    from plugins.business.agent.backend.builtin.task_session_application import (
        TaskSessionIdempotencyConflictV2,
    )

    raise TaskSessionIdempotencyConflictV2()


def _saga_unavailable_v2() -> Exception:
    from plugins.business.agent.backend.builtin.task_session_application import (
        TaskSessionSagaUnavailableV2,
    )

    return TaskSessionSagaUnavailableV2()


__all__ = [
    "TASK_SESSION_PROVIDER_MODULE_V2",
    "TASK_SESSION_PROVIDER_SERVICE_V2",
    "TASK_SESSION_REPOSITORIES_INJECT_V2",
    "SqlTaskSessionProjectAccessV2",
    "SqlTaskSessionRepositoryFactoryV2",
    "SqlTaskSessionSagaRepositoryV2",
    "TaskSessionJournalV2",
    "TaskSessionProjectAccessProtocolV2",
    "TaskSessionRepositoriesV2",
    "TaskSessionRepositoryFactoryProtocolV2",
    "TaskSessionSagaRepositoryProtocolV2",
    "task_session_repository_provider_definition_v2",
]
