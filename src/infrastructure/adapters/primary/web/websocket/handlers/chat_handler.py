"""
Chat Handlers for WebSocket

Handles send_message and stop_session message types.
"""

from __future__ import annotations

import asyncio
import contextlib
import logging
import uuid
from collections.abc import AsyncGenerator, Awaitable, Callable
from dataclasses import dataclass
from datetime import UTC, datetime
from pathlib import Path
from typing import TYPE_CHECKING, Any, Protocol, cast, override

from sqlalchemy import exists, select

from plugins.business.agent.backend.builtin.agent_definition import (
    AGENT_DEFINITION_RESOLVER_SERVICE_V2,
    AgentDefinitionResolverProtocolV2,
)
from src.application.services.agent_service import canonical_agent_client_turn_payload_hash
from src.application.services.chat_permission_admission_v2 import prepare_chat_permission_snapshot
from src.domain.model.agent import (
    Agent,
    AgentClientTurn,
    AgentClientTurnPayloadConflictError,
    AgentClientTurnStatus,
)
from src.domain.model.agent.display_content import validate_display_content
from src.domain.model.agent.execution.run_execution_placement import (
    InvalidExecutionTarget,
    parse_execution_target,
)
from src.domain.model.agent.execution_backend import execution_backend_from_metadata
from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.infrastructure.adapters.primary.web.conversation_access_application_authority_v2 import (
    conversation_access_application_authority_v2,
)
from src.infrastructure.adapters.primary.web.dependencies.feature_operation_v2 import (
    require_feature_operation_v2,
)
from src.infrastructure.adapters.primary.web.websocket.handlers.base_handler import (
    WebSocketMessageHandler,
)
from src.infrastructure.adapters.primary.web.websocket.message_context import MessageContext
from src.infrastructure.adapters.primary.web.websocket.scoped_chat_admission_v2 import (
    acquire_scoped_chat_turn_v2,
)
from src.infrastructure.adapters.secondary.common.base_repository import refresh_select_statement
from src.infrastructure.adapters.secondary.persistence.models import (
    Project,
    User,
    UserProject,
    UserTenant,
)
from src.infrastructure.adapters.secondary.persistence.sql_agent_run_authority import (
    ConversationExecutionIndex,
    ensure_chat_run_authority,
    execution_fields,
    load_conversation_execution_index,
    stamp_event_envelope,
)
from src.infrastructure.i18n import gettext as _
from src.infrastructure.plugins.v2.agent_turn_projection import current_agent_turn_service_v2
from src.infrastructure.plugins.v2.boundary import (
    OPERATION_DB_SESSION_SERVICE_V2,
    OPERATION_IDENTITY_SERVICE_V2,
    OPERATION_METADATA_SERVICE_V2,
    current_operation_context_v2,
)
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.scoped_boundary import pin_scoped_agent_turn_operation_v2
from src.infrastructure.plugins.v2.session_event_log import TURN_ADMITTED_EVENT_V2

if TYPE_CHECKING:
    from src.application.services.agent_service import AgentService
    from src.domain.model.agent import AgentExecutionEvent, Conversation
    from src.domain.model.agent.execution.event_time import EventTimeGenerator
    from src.infrastructure.adapters.secondary.persistence.sql_agent_execution_event_repository import (
        SqlAgentExecutionEventRepository,
    )

logger = logging.getLogger(__name__)

_CLIENT_MESSAGE_ID_MAX_LENGTH = 255
_PERMISSION_MODES = frozenset({"ask", "automatic", "full_access"})


def _agent_turn_error_data(exc: Exception) -> dict[str, str]:
    data = {"message": str(exc)}
    if isinstance(exc, RuntimeV2Error):
        data["code"] = exc.code
    return data


def _client_message_id_extra(message_id: str | None) -> dict[str, str] | None:
    return {"message_id": message_id} if message_id is not None else None


async def _validated_client_message_controls(
    context: MessageContext,
    *,
    message: dict[str, Any],
    conversation_id: object,
) -> tuple[str | None, str | None, str] | None:
    message_id = message.get("message_id")
    if message_id is not None and (
        not isinstance(message_id, str)
        or not message_id.strip()
        or len(message_id) > _CLIENT_MESSAGE_ID_MAX_LENGTH
    ):
        await context.send_error(
            _("message_id must be a non-empty string of at most 255 characters"),
            code="INVALID_MESSAGE_ID",
            conversation_id=(conversation_id if isinstance(conversation_id, str) else None),
        )
        return None
    client_message_id = message_id if isinstance(message_id, str) else None

    permission_mode = message.get("permission_mode")
    if permission_mode is not None and (
        not isinstance(permission_mode, str) or permission_mode not in _PERMISSION_MODES
    ):
        await context.send_error(
            _("permission_mode must be ask, automatic, or full_access"),
            code="INVALID_PERMISSION_MODE",
            conversation_id=(conversation_id if isinstance(conversation_id, str) else None),
            extra=_client_message_id_extra(client_message_id),
        )
        return None
    if "execution_target" not in message or message.get("execution_target") is None:
        execution_target = "cloud"
    else:
        try:
            execution_target = parse_execution_target(message.get("execution_target")).value
        except InvalidExecutionTarget:
            await context.send_error(
                _("execution_target must be local or cloud"),
                code="INVALID_EXECUTION_TARGET",
                conversation_id=(conversation_id if isinstance(conversation_id, str) else None),
                extra=_client_message_id_extra(client_message_id),
            )
            return None
    if execution_target == "local":
        await context.send_error(
            _("Local execution is not available on the cloud chat path"),
            code="LOCAL_EXECUTION_UNAVAILABLE",
            conversation_id=(conversation_id if isinstance(conversation_id, str) else None),
            extra=_client_message_id_extra(client_message_id),
        )
        return None
    return client_message_id, permission_mode, execution_target


async def _stream_execution_index(
    db: object,
    *,
    conversation_id: str,
) -> ConversationExecutionIndex:
    """Load run placements when the caller holds a database session.

    Live envelopes still stream when a unit fixture passes a sentinel without
    ``execute``. Unknown runs stay the cloud default.
    """

    if not callable(getattr(db, "execute", None)):
        return ConversationExecutionIndex({})
    return await load_conversation_execution_index(
        cast(Any, db),
        conversation_id=conversation_id,
    )


class _ExternalACPSessionResult(Protocol):
    session_id: str


class _ExternalACPPromptResult(Protocol):
    updates: list[dict[str, Any]]
    result: dict[str, Any] | None


class _ExternalACPService(Protocol):
    async def new_session(
        self,
        *,
        agent_id: str,
        owner_user_id: str,
        cwd: str,
        additional_directories: list[str] | None,
        mcp_servers: list[dict[str, Any]],
        tenant_id: str | None,
        field_meta: dict[str, Any] | None,
    ) -> _ExternalACPSessionResult: ...

    async def prompt(
        self,
        *,
        agent_id: str,
        session_id: str,
        owner_user_id: str,
        prompt: list[dict[str, str]],
        message_id: str | None,
        tenant_id: str | None,
    ) -> _ExternalACPPromptResult: ...

    async def close(
        self,
        *,
        agent_id: str,
        session_id: str,
        owner_user_id: str,
        tenant_id: str | None,
    ) -> object: ...


@dataclass(slots=True)
class _ExternalACPExecutionState:
    event_repo: SqlAgentExecutionEventRepository
    time_gen: EventTimeGenerator
    user_msg_id: str
    assistant_msg_id: str


@dataclass(frozen=True, slots=True)
class _ClientTurnAdmission:
    """Authoritative admission result for one WebSocket send_message request."""

    payload_hash: str | None
    turn: AgentClientTurn | None
    created: bool = False

    @property
    def should_start(self) -> bool:
        return self.turn is None or self.turn.status == AgentClientTurnStatus.ACCEPTED


_CLIENT_APP_MODEL_CONTEXT_DENYLIST = frozenset(
    {
        "active_execution_root",
        "additional_instructions",
        "attempt_worktree",
        "code_context",
        "context_type",
        "iteration_review",
        "root_goal_task_id",
        "runtime_limits",
        "task_authority",
        "verification_judge",
        "workspace_binding",
        "workspace_id",
        "workspace_planner",
        "workspace_root_override",
        "workspace_session_role",
        "workspace_tool_mode",
        "workspace_turn_type",
        "workspace_verification_integrity",
        "worktree_setup",
    }
)


def _sanitize_client_app_model_context(value: object) -> dict[str, Any] | None:
    """Drop server-owned workspace runtime fields from browser-supplied context."""
    if not isinstance(value, dict):
        return None
    sanitized = {
        key: item
        for key, item in value.items()
        if isinstance(key, str) and key not in _CLIENT_APP_MODEL_CONTEXT_DENYLIST
    }
    return sanitized or None


async def _validated_display_content(
    context: MessageContext,
    message: dict[str, Any],
    conversation_id: object,
    client_message_id: str | None,
) -> dict[str, str] | None:
    if "display_content" not in message:
        return {}
    try:
        return {"display_content": validate_display_content(message["display_content"])}
    except ValueError:
        await context.send_error(
            _("Invalid display content"),
            code="INVALID_DISPLAY_CONTENT",
            conversation_id=conversation_id if isinstance(conversation_id, str) else None,
            extra=_client_message_id_extra(client_message_id),
        )
        return None


class SendMessageHandler(WebSocketMessageHandler):
    """Handle send_message: Start agent execution."""

    @property
    @override
    def message_type(self) -> str:
        return "send_message"

    @override
    async def handle(self, context: MessageContext, message: dict[str, Any]) -> None:
        """Handle send_message: Start agent execution."""
        conversation_id = message.get("conversation_id")
        user_message = message.get("message")
        project_id = message.get("project_id")
        preferred_language = message.get("preferred_language")
        attachment_ids = message.get("attachment_ids")
        file_metadata = message.get("file_metadata")
        forced_skill_name = message.get("forced_skill_name")
        app_model_context = _sanitize_client_app_model_context(message.get("app_model_context"))
        image_attachments = message.get("image_attachments")
        agent_id = message.get("agent_id")
        raw_mentions = message.get("mentions")
        mentions = (
            [m for m in raw_mentions if isinstance(m, str)]
            if isinstance(raw_mentions, list)
            else None
        )

        if (
            controls := await _validated_client_message_controls(
                context,
                message=message,
                conversation_id=conversation_id,
            )
        ) is None:
            return
        client_message_id, permission_mode, execution_target = controls
        if (
            presentation := await _validated_display_content(
                context, message, conversation_id, client_message_id
            )
        ) is None:
            return
        if not all([conversation_id, user_message, project_id]):
            await context.send_error(
                "Missing required fields: conversation_id, message, project_id",
                code="INVALID_SEND_MESSAGE",
                conversation_id=conversation_id if isinstance(conversation_id, str) else None,
                extra=_client_message_id_extra(client_message_id),
            )
            return

        # Type narrowing: after the guard above, these are guaranteed to be non-None strings
        assert isinstance(conversation_id, str)
        assert isinstance(user_message, str)
        assert isinstance(project_id, str)
        # Fallback: when the client did not specify a per-message language,
        # use the authenticated user's stored preference.
        if preferred_language not in {"en-US", "zh-CN"}:
            preferred_language = await _resolve_user_preferred_language(context)

        client_execution_payload = {
            "agent_id": agent_id,
            "app_model_context": app_model_context,
            "attachment_ids": attachment_ids,
            "file_metadata": file_metadata,
            "forced_skill_name": forced_skill_name,
            "image_attachments": image_attachments,
            "mentions": mentions,
            "message": user_message,
            "permission_mode": permission_mode,
            "preferred_language": preferred_language,
            "project_id": project_id,
            **presentation,
        }

        try:
            async with conversation_access_application_authority_v2(
                context,
                conversation_id=conversation_id,
            ) as authority:
                conversation = await authority.service.find_by_id(conversation_id)

                if not conversation:
                    await context.send_error(
                        "Conversation not found",
                        code="CONVERSATION_NOT_FOUND",
                        conversation_id=conversation_id,
                        extra=_client_message_id_extra(client_message_id),
                    )
                    return

                if not await _conversation_scope_is_active(
                    context,
                    conversation=conversation,
                    project_id=project_id,
                ):
                    await context.send_error(
                        "You do not have permission to access this conversation",
                        code="CONVERSATION_ACCESS_DENIED",
                        conversation_id=conversation_id,
                        extra=_client_message_id_extra(client_message_id),
                    )
                    return

                await _require_chat_feature_v2(context, conversation)
                permission_snapshot = await prepare_chat_permission_snapshot(
                    cast(Any, conversation), permission_mode
                )
                admission = await _admit_client_turn(
                    context,
                    conversation_id=conversation_id,
                    project_id=project_id,
                    message_id=client_message_id,
                    execution_payload=client_execution_payload,
                )
                if admission is None:
                    return

                execution_message_id = (
                    admission.turn.execution_message_id
                    if admission.turn is not None
                    else str(uuid.uuid4())
                )
                run = await ensure_chat_run_authority(
                    context.db,
                    conversation=cast(Any, conversation),
                    run_id=execution_message_id,
                    request_message=user_message,
                    client_message_id=client_message_id,
                    app_model_context=app_model_context,
                    permission_mode=permission_mode,
                    permission_snapshot=permission_snapshot,
                    execution_target=execution_target,
                )

                # Auto-subscribe this session to this conversation
                await context.connection_manager.subscribe(context.session_id, conversation_id)

                # Send acknowledgment
                ack_fields: dict[str, Any] = {
                    "conversation_id": conversation_id,
                    "execution_message_id": execution_message_id,
                    "run_id": run.id,
                    "run_revision": run.revision,
                    **execution_fields(run),
                }
                if client_message_id is not None:
                    ack_fields["message_id"] = client_message_id
                    assert admission.turn is not None
                    ack_fields.update(
                        {
                            "outcome": "accepted",
                            "replayed": not admission.created,
                            "turn_status": admission.turn.status.value,
                            "execution_message_id": admission.turn.execution_message_id,
                        }
                    )
                await context.send_ack("send_message", **ack_fields)

            if admission.should_start:
                task = asyncio.create_task(
                    stream_agent_to_websocket_with_fresh_session(
                        context=context,
                        conversation_id=conversation_id,
                        user_message=user_message,
                        display_content=presentation.get("display_content"),
                        project_id=project_id,
                        preferred_language=preferred_language,
                        attachment_ids=attachment_ids,
                        file_metadata=file_metadata,
                        forced_skill_name=forced_skill_name,
                        app_model_context=app_model_context,
                        image_attachments=image_attachments,
                        agent_id=agent_id,
                        mentions=mentions,
                        client_message_id=client_message_id,
                        client_payload_hash=admission.payload_hash,
                        execution_message_id=(execution_message_id),
                    )
                )
                context.connection_manager.add_bridge_task(
                    context.session_id,
                    conversation_id,
                    task,
                )

        except Exception as e:
            logger.error(f"[WS] Error handling send_message: {e}", exc_info=True)
            await context.send_error(
                str(e),
                code=e.code if isinstance(e, RuntimeV2Error) else None,
                conversation_id=conversation_id,
                extra=_client_message_id_extra(client_message_id),
            )


async def _require_chat_feature_v2(context: MessageContext, conversation: Conversation) -> None:
    user = await context.db.scalar(
        refresh_select_statement(select(User).where(User.id == context.user_id))
    )
    if user is None:
        raise RuntimeV2Error("scope_read_forbidden", "chat user is unavailable")
    await require_feature_operation_v2(
        request=context.websocket,
        db=context.db,
        current_user=user,
        feature_ids=("tenant-agent-workspace",),
        scope=ScopeV2(
            kind=ScopeKindV2.PROJECT,
            tenant_id=conversation.tenant_id,
            project_id=conversation.project_id,
        ),
    )


class StopSessionHandler(WebSocketMessageHandler):
    """Handle stop_session: Cancel ongoing agent execution."""

    @property
    @override
    def message_type(self) -> str:
        return "stop_session"

    @override
    async def handle(self, context: MessageContext, message: dict[str, Any]) -> None:
        """Handle stop_session: Cancel ongoing agent execution."""
        conversation_id = message.get("conversation_id")

        if not conversation_id:
            await context.send_error("Missing conversation_id")
            return

        try:
            async with conversation_access_application_authority_v2(
                context,
                conversation_id=conversation_id,
            ) as authority:
                conversation = await authority.service.find_by_id(conversation_id)
                if not conversation:
                    await context.send_error(
                        "Conversation not found",
                        conversation_id=conversation_id,
                    )
                    return
                if (
                    conversation.tenant_id != context.tenant_id
                    or conversation.user_id != context.user_id
                ):
                    await context.send_error("Access denied", conversation_id=conversation_id)
                    return

                # Keep the bridge alive: the worker publishes the authoritative terminal event.
                if context.container.redis_client is not None:
                    from src.infrastructure.agent.native_computer_use.broker import (
                        NativeComputerBroker,
                    )

                    await NativeComputerBroker(context.container.redis_client).cancel_conversation(
                        conversation.id,
                        user_id=context.user_id,
                        tenant_id=context.tenant_id,
                        project_id=conversation.project_id,
                    )
                from src.application.services.agent.runtime_cancellation import (
                    cancel_conversation_runtime,
                )

                runtime_cancellation = await cancel_conversation_runtime(conversation)
                cancelled = runtime_cancellation.cancelled

                if runtime_cancellation.ray_error is not None and not cancelled:
                    await context.send_error(
                        "Failed to stop session",
                        code="STOP_SESSION_FAILED",
                        conversation_id=conversation_id,
                    )
                    return

                if not cancelled:
                    await context.send_error(
                        "No running session found to stop",
                        code="SESSION_NOT_RUNNING",
                        conversation_id=conversation_id,
                    )
                    return

                # Send acknowledgment
                await context.send_ack("stop_session", conversation_id=conversation_id)

        except Exception as e:
            logger.error(f"[WS] Error stopping session: {e}", exc_info=True)
            await context.send_error(
                str(e),
                code=e.code if isinstance(e, RuntimeV2Error) else None,
                conversation_id=conversation_id,
            )


# =============================================================================
# Helper Functions
# =============================================================================


async def _conversation_scope_is_active(
    context: MessageContext,
    *,
    conversation: Conversation,
    project_id: str,
) -> bool:
    """Validate the complete persisted scope for one conversation turn."""
    if (
        conversation.user_id != context.user_id
        or conversation.tenant_id != context.tenant_id
        or conversation.project_id != project_id
    ):
        return False

    statement = select(Project.id).where(
        Project.id == project_id,
        Project.tenant_id == context.tenant_id,
        exists(
            select(UserProject.id).where(
                UserProject.user_id == context.user_id,
                UserProject.project_id == project_id,
            )
        ),
        exists(
            select(UserTenant.id).where(
                UserTenant.user_id == context.user_id,
                UserTenant.tenant_id == context.tenant_id,
            )
        ),
    )
    result = await context.db.execute(refresh_select_statement(statement))
    return result.scalar_one_or_none() is not None


async def _client_turn_execution_is_materialized(
    context: MessageContext,
    *,
    conversation_id: str,
    execution_message_id: str,
) -> bool:
    """Confirm a STARTED ledger row has its atomically committed user event."""
    from src.infrastructure.adapters.secondary.persistence.models import (
        AgentExecutionEvent as DBAgentExecutionEvent,
    )

    result = await context.db.execute(
        refresh_select_statement(
            select(DBAgentExecutionEvent.id)
            .where(
                DBAgentExecutionEvent.conversation_id == conversation_id,
                DBAgentExecutionEvent.message_id == execution_message_id,
                DBAgentExecutionEvent.event_type.in_(("user_message", TURN_ADMITTED_EVENT_V2)),
            )
            .limit(1)
        )
    )
    return result.scalar_one_or_none() is not None


async def _send_client_turn_conflict(
    context: MessageContext,
    *,
    conversation_id: str,
    message_id: str,
) -> None:
    await context.send_error(
        _("message_id is already bound to a different request"),
        code="MESSAGE_ID_CONFLICT",
        conversation_id=conversation_id,
        extra={"message_id": message_id},
    )


async def _send_unconfirmed_client_turn(
    context: MessageContext,
    *,
    conversation_id: str,
    message_id: str,
    turn: AgentClientTurn,
) -> None:
    await context.send_error(
        _("The accepted agent turn has no durable execution record"),
        code="TURN_START_UNCONFIRMED",
        conversation_id=conversation_id,
        extra={
            "message_id": message_id,
            "turn_status": turn.status.value,
            "recovery": "manual_reconciliation_required",
        },
    )


async def _pending_hitl_requests(
    context: MessageContext,
    *,
    conversation_id: str,
    project_id: str,
) -> list[Any]:
    from src.infrastructure.adapters.secondary.persistence.sql_hitl_request_repository import (
        SqlHITLRequestRepository,
    )

    return await SqlHITLRequestRepository(context.db).get_pending_by_conversation(
        conversation_id=conversation_id,
        tenant_id=context.tenant_id,
        project_id=project_id,
        exclude_expired=True,
    )


async def _send_pending_hitl_error(
    context: MessageContext,
    *,
    conversation_id: str,
    message_id: str | None,
    pending_hitl: list[Any],
) -> None:
    from src.infrastructure.agent.hitl.utils import resolve_trusted_hitl_type

    pending_types = [
        resolve_trusted_hitl_type(request) or request.request_type.value for request in pending_hitl
    ]
    await context.send_error(
        f"Agent is waiting for your response. Please complete the pending "
        f"{', '.join(pending_types)} request(s) before sending new messages.",
        code="HITL_PENDING",
        conversation_id=conversation_id,
        extra={
            **({"message_id": message_id} if message_id is not None else {}),
            "pending_requests": [
                {
                    "request_id": request.id,
                    "request_type": resolve_trusted_hitl_type(request)
                    or request.request_type.value,
                    "question": request.question,
                }
                for request in pending_hitl
            ],
        },
    )


async def _admit_client_turn(
    context: MessageContext,
    *,
    conversation_id: str,
    project_id: str,
    message_id: str | None,
    execution_payload: dict[str, Any],
) -> _ClientTurnAdmission | None:
    """Durably accept, replay, or reject one structured client turn."""
    payload_hash = (
        canonical_agent_client_turn_payload_hash(execution_payload)
        if message_id is not None
        else None
    )
    repository = None
    turn = None

    if message_id is not None:
        from src.infrastructure.adapters.secondary.persistence.sql_agent_client_turn_repository import (
            SqlAgentClientTurnRepository,
        )

        assert payload_hash is not None
        repository = SqlAgentClientTurnRepository(context.db)
        turn = await repository.find(conversation_id, message_id)
        if turn is not None and turn.payload_hash != payload_hash:
            await context.db.rollback()
            await _send_client_turn_conflict(
                context,
                conversation_id=conversation_id,
                message_id=message_id,
            )
            return None
        if turn is not None and turn.status == AgentClientTurnStatus.STARTED:
            materialized = await _client_turn_execution_is_materialized(
                context,
                conversation_id=conversation_id,
                execution_message_id=turn.execution_message_id,
            )
            await context.db.commit()
            if not materialized:
                await _send_unconfirmed_client_turn(
                    context,
                    conversation_id=conversation_id,
                    message_id=message_id,
                    turn=turn,
                )
                return None
        elif turn is not None:
            await context.db.commit()

    if turn is None or turn.status == AgentClientTurnStatus.ACCEPTED:
        pending_hitl = await _pending_hitl_requests(
            context,
            conversation_id=conversation_id,
            project_id=project_id,
        )
        if pending_hitl:
            await _send_pending_hitl_error(
                context,
                conversation_id=conversation_id,
                message_id=message_id,
                pending_hitl=pending_hitl,
            )
            return None
        if turn is not None:
            await context.db.commit()

    if repository is not None and turn is None:
        assert message_id is not None
        assert payload_hash is not None
        try:
            claim = await repository.claim_and_commit(
                conversation_id=conversation_id,
                client_message_id=message_id,
                payload_hash=payload_hash,
            )
        except AgentClientTurnPayloadConflictError:
            await _send_client_turn_conflict(
                context,
                conversation_id=conversation_id,
                message_id=message_id,
            )
            return None
        return _ClientTurnAdmission(
            payload_hash=payload_hash,
            turn=claim.turn,
            created=claim.created,
        )

    return _ClientTurnAdmission(
        payload_hash=payload_hash,
        turn=turn,
    )


async def _resolve_user_preferred_language(context: MessageContext) -> str | None:
    """Look up the authenticated user's stored preferred_language.

    Returns one of {"en-US", "zh-CN"} or None if unset/invalid.
    """
    try:
        from sqlalchemy import select

        from src.infrastructure.adapters.secondary.common.base_repository import (
            refresh_select_statement,
        )
        from src.infrastructure.adapters.secondary.persistence.models import User as DBUser

        result = await context.db.execute(
            refresh_select_statement(
                select(DBUser.preferred_language).where(DBUser.id == context.user_id)
            )
        )
        value = result.scalar_one_or_none()
        if isinstance(value, str) and value in {"en-US", "zh-CN"}:
            return value
    except Exception:
        logger.debug("[WS] Failed to load user preferred_language", exc_info=True)
    return None


async def _load_external_acp_backend(
    context: MessageContext,
    *,
    agent_id: str | None,
    project_id: str,
) -> tuple[Agent, dict[str, Any]] | None:
    if not agent_id:
        return None
    operation = current_operation_context_v2()
    resolver = operation.require(AGENT_DEFINITION_RESOLVER_SERVICE_V2)
    if not isinstance(resolver, AgentDefinitionResolverProtocolV2):
        raise RuntimeV2Error(
            "invalid_agent_definition_resolver",
            "external ACP backend requires the generation-owned Agent Definition resolver",
        )
    resolved = await resolver.resolve(
        agent_id=agent_id,
        tenant_id=context.tenant_id,
        project_id=project_id,
    )
    if resolved is None:
        return None
    if not isinstance(resolved, Agent):
        raise RuntimeV2Error(
            "invalid_agent_definition",
            "external ACP backend received an invalid Agent Definition",
        )
    agent = resolved
    backend = execution_backend_from_metadata(agent.metadata)
    if backend["type"] != "acp_external":
        return None
    return agent, dict(backend)


async def _ensure_external_acp_chat_admin(context: MessageContext) -> None:
    result = await context.db.execute(
        refresh_select_statement(
            select(UserTenant.role).where(
                UserTenant.user_id == context.user_id,
                UserTenant.tenant_id == context.tenant_id,
            )
        )
    )
    role = result.scalar_one_or_none()
    if role not in {"admin", "owner"}:
        raise PermissionError("Admin access required for external ACP agents")


def _has_external_acp_unsupported_payload(
    *,
    attachment_ids: list[str] | None,
    file_metadata: list[dict[str, Any]] | None,
    forced_skill_name: str | None,
    image_attachments: list[str] | None,
    mentions: list[str] | None,
) -> bool:
    return bool(
        attachment_ids or file_metadata or forced_skill_name or image_attachments or mentions
    )


def _resolve_external_acp_cwd(agent: Agent) -> str:
    candidates = [
        getattr(agent, "workspace_dir", None),
        getattr(getattr(agent, "workspace_config", None), "base_path", None),
    ]
    for candidate in candidates:
        if isinstance(candidate, str) and candidate.strip():
            path = Path(candidate).expanduser()
            return str(path if path.is_absolute() else Path.cwd() / path)
    return str(Path.cwd())


def _get_external_acp_update(item: dict[str, Any]) -> dict[str, Any] | None:
    update = item.get("update")
    if isinstance(update, dict):
        return update
    params = item.get("params")
    if isinstance(params, dict) and isinstance(params.get("update"), dict):
        return cast(dict[str, Any], params["update"])
    return None


_EXTERNAL_ACP_TOOL_OUTPUT_MAX_CHARS = 2000
_EXTERNAL_ACP_META_KEYS = (
    "sessionUpdate",
    "session_update",
    "toolCallId",
    "tool_call_id",
    "kind",
    "status",
    "title",
)


def _text_from_external_acp_content(content: object) -> str:
    text = ""
    if isinstance(content, list):
        text = "".join(_text_from_external_acp_content(item) for item in content)
    elif isinstance(content, dict):
        if isinstance(content.get("text"), str):
            text = str(content["text"])
        elif isinstance(content.get("content"), str):
            text = str(content["content"])
        elif (nested := content.get("content")) is not None:
            text = _text_from_external_acp_content(nested)
    elif isinstance(content, str):
        text = content
    return text


def _compact_external_acp_text(
    text: str, max_chars: int = _EXTERNAL_ACP_TOOL_OUTPUT_MAX_CHARS
) -> str:
    value = text.strip()
    if len(value) <= max_chars:
        return value
    return value[:max_chars].rstrip() + "\n... [truncated]"


def _external_acp_update_meta(update: dict[str, Any]) -> dict[str, Any]:
    meta: dict[str, Any] = {}
    for key in _EXTERNAL_ACP_META_KEYS:
        value = update.get(key)
        if isinstance(value, str | int | float | bool):
            meta[key] = value
    return meta


def _external_acp_update_kind(update: dict[str, Any]) -> str:
    value = update.get("sessionUpdate") or update.get("session_update")
    return str(value or "")


def _external_acp_update_text(update: dict[str, Any]) -> str:
    return _text_from_external_acp_content(update.get("content"))


def _extract_external_acp_result_text(result: dict[str, Any] | None) -> str:
    if not isinstance(result, dict):
        return ""
    for key in ("content", "text", "message", "output"):
        value = result.get(key)
        if isinstance(value, str) and value:
            return value
    content = result.get("content")
    if isinstance(content, list):
        chunks = [_text_from_external_acp_content(item) for item in content]
        return "".join(chunk for chunk in chunks if chunk)
    return ""


def _external_acp_event_content(event_data: dict[str, Any]) -> str:
    content = event_data.get("content")
    if isinstance(content, str):
        return content.strip()
    if isinstance(content, list):
        return "".join(_text_from_external_acp_content(item) for item in content).strip()
    return ""


def _format_external_acp_prompt_with_history(
    *,
    user_message: str,
    history: list[tuple[str, str]],
    max_chars: int = 6000,
) -> str:
    if not history:
        return user_message

    lines: list[str] = []
    remaining = max_chars
    for role, content in reversed(history):
        normalized = " ".join(content.split())
        if not normalized:
            continue
        prefix = "User" if role == "user" else "Assistant"
        line = f"{prefix}: {normalized}"
        if len(line) > remaining:
            line = line[: max(0, remaining - 1)] + "…"
        lines.append(line)
        remaining -= len(line)
        if remaining <= 0:
            break
    lines.reverse()

    if not lines:
        return user_message
    return (
        "Conversation context from previous MemStack turns:\n"
        + "\n".join(lines)
        + "\n\nCurrent user request:\n"
        + user_message
    )


async def _build_external_acp_prompt_text(
    context: MessageContext,
    *,
    conversation_id: str,
    user_message: str,
) -> str:
    from src.infrastructure.adapters.secondary.persistence.sql_agent_execution_event_repository import (
        SqlAgentExecutionEventRepository,
    )

    event_repo = SqlAgentExecutionEventRepository(context.db)
    events = await event_repo.get_events(
        conversation_id=conversation_id,
        limit=24,
        event_types={"user_message", "assistant_message", TURN_ADMITTED_EVENT_V2},
    )
    history: list[tuple[str, str]] = []
    for event in events:
        data = event.event_data if isinstance(event.event_data, dict) else {}
        role = data.get("role")
        if role not in {"user", "assistant"}:
            role = "assistant" if event.event_type == "assistant_message" else "user"
        content = _external_acp_event_content(data)
        if content:
            history.append((str(role), content))
    return _format_external_acp_prompt_with_history(user_message=user_message, history=history[-8:])


def _new_execution_event(
    *,
    conversation_id: str,
    message_id: str,
    event_type: str,
    data: dict[str, Any],
    event_time_us: int,
    event_counter: int,
) -> AgentExecutionEvent:
    from src.domain.model.agent import AgentExecutionEvent

    enriched = {
        **data,
        "message_id": data.get("message_id") or message_id,
        "event_time_us": event_time_us,
        "event_counter": event_counter,
    }
    return AgentExecutionEvent(
        id=str(uuid.uuid4()),
        conversation_id=conversation_id,
        message_id=message_id,
        event_type=event_type,
        event_data=enriched,
        event_time_us=event_time_us,
        event_counter=event_counter,
        created_at=datetime.now(UTC),
    )


async def _broadcast_external_acp_event(
    context: MessageContext,
    *,
    conversation_id: str,
    event_type: str,
    data: dict[str, Any],
    event_time_us: int | None = None,
    event_counter: int | None = None,
) -> None:
    await context.connection_manager.broadcast_to_conversation(
        conversation_id,
        {
            "type": event_type,
            "conversation_id": conversation_id,
            "data": data,
            "timestamp": datetime.now(UTC).isoformat(),
            "event_time_us": event_time_us,
            "event_counter": event_counter,
        },
    )


async def _load_external_acp_service(
    context: MessageContext,
    *,
    acp_agent_key: str,
) -> _ExternalACPService:
    from src.infrastructure.acp.client import get_external_agent_service
    from src.infrastructure.acp.tenant_config import runtime_config_from_row
    from src.infrastructure.adapters.secondary.persistence.sql_acp_external_agent_config_repository import (
        ACPExternalAgentConfigRepository,
    )

    config_repo = ACPExternalAgentConfigRepository(context.db)
    rows = await config_repo.list_by_tenant(context.tenant_id)
    target_row = next((row for row in rows if row.agent_key == acp_agent_key), None)
    if target_row is None:
        raise ValueError("ACP external agent is not configured")
    if not target_row.enabled:
        raise ValueError("ACP external agent is disabled")

    service = get_external_agent_service()
    service.set_tenant_configs(
        context.tenant_id,
        [runtime_config_from_row(row) for row in rows],
    )
    return cast(_ExternalACPService, service)


async def _create_external_acp_user_event(
    context: MessageContext,
    *,
    conversation_id: str,
    user_message: str,
    agent: Agent,
    execution_message_id: str | None = None,
    display_content: str | None = None,
) -> _ExternalACPExecutionState:
    from src.domain.model.agent.execution.event_time import EventTimeGenerator
    from src.infrastructure.adapters.secondary.persistence.sql_agent_execution_event_repository import (
        SqlAgentExecutionEventRepository,
    )

    event_repo = SqlAgentExecutionEventRepository(context.db)
    last_time_us, last_counter = await event_repo.get_last_event_time(conversation_id)
    time_gen = EventTimeGenerator(last_time_us=last_time_us, last_counter=last_counter)
    user_msg_id = execution_message_id or str(uuid.uuid4())
    assistant_msg_id = str(uuid.uuid4())

    next_time_us, next_counter = time_gen.next()
    presentation = (
        {}
        if display_content is None
        else {"display_content": validate_display_content(display_content)}
    )
    user_event = _new_execution_event(
        conversation_id=conversation_id,
        message_id=user_msg_id,
        event_type="user_message",
        data={
            "id": user_msg_id,
            "role": "user",
            "content": user_message,
            "created_at": datetime.now(UTC).isoformat(),
            "agent_id": agent.id,
            **presentation,
        },
        event_time_us=next_time_us,
        event_counter=next_counter,
    )
    await event_repo.save(user_event)
    await context.db.commit()

    await _broadcast_external_acp_event(
        context,
        conversation_id=conversation_id,
        event_type="message",
        data={
            "id": user_msg_id,
            "role": "user",
            "content": user_message,
            "created_at": user_event.created_at.isoformat(),
            "agent_id": agent.id,
            **presentation,
        },
        event_time_us=next_time_us,
        event_counter=next_counter,
    )
    await _broadcast_external_acp_event(
        context,
        conversation_id=conversation_id,
        event_type="text_start",
        data={"message_id": user_msg_id, "agent_id": agent.id},
    )

    return _ExternalACPExecutionState(
        event_repo=event_repo,
        time_gen=time_gen,
        user_msg_id=user_msg_id,
        assistant_msg_id=assistant_msg_id,
    )


def _append_external_acp_update_event(
    *,
    live_events: list[tuple[str, dict[str, Any]]],
    assistant_text_chunks: list[str],
    update: dict[str, Any],
    agent_id: str,
    user_msg_id: str,
) -> None:
    kind = _external_acp_update_kind(update)
    text = _external_acp_update_text(update)
    if kind == "agent_message_chunk" and text:
        assistant_text_chunks.append(text)
        live_events.append(
            (
                "text_delta",
                {
                    "delta": text,
                    "message_id": user_msg_id,
                    "agent_id": agent_id,
                    "_meta": {"acp": update},
                },
            )
        )
    elif kind == "agent_thought_chunk" and text:
        live_events.append(
            (
                "thought_delta",
                {
                    "delta": text,
                    "message_id": user_msg_id,
                    "agent_id": agent_id,
                    "_meta": {"acp": update},
                },
            )
        )
    elif kind == "tool_call":
        call_id = str(update.get("toolCallId") or update.get("tool_call_id") or uuid.uuid4())
        tool_name = str(update.get("title") or update.get("kind") or "acp_tool")
        tool_input = {
            key: value
            for key in ("title", "kind", "status")
            if isinstance((value := update.get(key)), str) and value
        }
        live_events.append(
            (
                "act",
                {
                    "tool_name": tool_name,
                    "tool_input": tool_input or {"type": "acp_tool_call"},
                    "tool_execution_id": call_id,
                    "message_id": user_msg_id,
                    "_meta": {"acp": _external_acp_update_meta(update)},
                },
            )
        )
    elif kind == "tool_call_update":
        call_id = str(update.get("toolCallId") or update.get("tool_call_id") or uuid.uuid4())
        observation = _compact_external_acp_text(text or str(update.get("status") or "updated"))
        live_events.append(
            (
                "observe",
                {
                    "tool_name": str(update.get("title") or "acp_tool"),
                    "tool_execution_id": call_id,
                    "observation": observation,
                    "result": observation,
                    "message_id": user_msg_id,
                    "_meta": {"acp": _external_acp_update_meta(update)},
                },
            )
        )


def _collect_external_acp_live_events(
    prompt_result: _ExternalACPPromptResult,
    *,
    agent: Agent,
    user_msg_id: str,
) -> tuple[str, list[tuple[str, dict[str, Any]]]]:
    assistant_text_chunks: list[str] = []
    live_events: list[tuple[str, dict[str, Any]]] = []
    for item in prompt_result.updates:
        update = _get_external_acp_update(item)
        if update is not None:
            _append_external_acp_update_event(
                live_events=live_events,
                assistant_text_chunks=assistant_text_chunks,
                update=update,
                agent_id=agent.id,
                user_msg_id=user_msg_id,
            )

    fallback_text = _extract_external_acp_result_text(prompt_result.result)
    if not assistant_text_chunks and fallback_text:
        assistant_text_chunks.append(fallback_text)
        live_events.append(
            (
                "text_delta",
                {
                    "delta": fallback_text,
                    "message_id": user_msg_id,
                    "agent_id": agent.id,
                },
            )
        )
    return "".join(assistant_text_chunks), live_events


async def _run_external_acp_prompt(
    service: _ExternalACPService,
    context: MessageContext,
    *,
    acp_agent_key: str,
    agent: Agent,
    project_id: str,
    user_message: str,
    user_msg_id: str,
) -> tuple[str, list[tuple[str, dict[str, Any]]]]:
    session_result = None
    try:
        session_result = await service.new_session(
            agent_id=acp_agent_key,
            owner_user_id=context.user_id,
            cwd=_resolve_external_acp_cwd(agent),
            additional_directories=None,
            mcp_servers=[],
            tenant_id=context.tenant_id,
            field_meta={
                "memstack": {
                    "projectId": project_id,
                    "agentDefinitionId": agent.id,
                }
            },
        )
        prompt_result = await service.prompt(
            agent_id=acp_agent_key,
            session_id=session_result.session_id,
            owner_user_id=context.user_id,
            prompt=[{"type": "text", "text": user_message}],
            message_id=user_msg_id,
            tenant_id=context.tenant_id,
        )
        return _collect_external_acp_live_events(
            prompt_result,
            agent=agent,
            user_msg_id=user_msg_id,
        )
    finally:
        if session_result is not None:
            with contextlib.suppress(Exception):
                await service.close(
                    agent_id=acp_agent_key,
                    session_id=session_result.session_id,
                    owner_user_id=context.user_id,
                    tenant_id=context.tenant_id,
                )


async def _persist_external_acp_completion(
    context: MessageContext,
    *,
    conversation_id: str,
    state: _ExternalACPExecutionState,
    live_events: list[tuple[str, dict[str, Any]]],
    assistant_text: str,
    agent: Agent,
    acp_agent_key: str,
) -> None:
    persisted_events = []
    for event_type, data in live_events:
        next_time_us, next_counter = state.time_gen.next()
        await _broadcast_external_acp_event(
            context,
            conversation_id=conversation_id,
            event_type=event_type,
            data=data,
            event_time_us=next_time_us,
            event_counter=next_counter,
        )
        if event_type not in {"text_delta", "thought_delta"}:
            persisted_events.append(
                _new_execution_event(
                    conversation_id=conversation_id,
                    message_id=state.user_msg_id,
                    event_type=event_type,
                    data=data,
                    event_time_us=next_time_us,
                    event_counter=next_counter,
                )
            )

    final_event_specs: list[tuple[str, dict[str, Any]]] = [
        (
            "text_end",
            {
                "full_text": assistant_text,
                "message_id": state.user_msg_id,
                "agent_id": agent.id,
            },
        ),
        (
            "assistant_message",
            {
                "id": state.assistant_msg_id,
                "role": "assistant",
                "content": assistant_text,
                "created_at": datetime.now(UTC).isoformat(),
                "message_id": state.user_msg_id,
                "agent_id": agent.id,
                "metadata": {
                    "source": "acp_external",
                    "acp_agent_key": acp_agent_key,
                },
            },
        ),
        (
            "complete",
            {
                "content": assistant_text,
                "message_id": state.user_msg_id,
                "assistant_message_id": state.assistant_msg_id,
                "agent_id": agent.id,
            },
        ),
    ]
    for event_type, data in final_event_specs:
        next_time_us, next_counter = state.time_gen.next()
        if event_type != "assistant_message":
            await _broadcast_external_acp_event(
                context,
                conversation_id=conversation_id,
                event_type=event_type,
                data=data,
                event_time_us=next_time_us,
                event_counter=next_counter,
            )
        persisted_events.append(
            _new_execution_event(
                conversation_id=conversation_id,
                message_id=state.user_msg_id,
                event_type=event_type,
                data=data,
                event_time_us=next_time_us,
                event_counter=next_counter,
            )
        )

    await state.event_repo.save_batch(persisted_events)
    await context.db.commit()


async def _stream_external_acp_agent_definition(
    context: MessageContext,
    conversation_id: str,
    user_message: str,
    project_id: str,
    *,
    agent: Agent,
    backend: dict[str, Any],
    execution_message_id: str | None = None,
    display_content: str | None = None,
) -> None:
    acp_agent_key = str(backend["acp_agent_key"])
    service = await _load_external_acp_service(context, acp_agent_key=acp_agent_key)
    prompt_text = await _build_external_acp_prompt_text(
        context,
        conversation_id=conversation_id,
        user_message=user_message,
    )
    state = await _create_external_acp_user_event(
        context,
        conversation_id=conversation_id,
        user_message=user_message,
        display_content=display_content,
        agent=agent,
        execution_message_id=execution_message_id,
    )
    assistant_text, live_events = await _run_external_acp_prompt(
        service,
        context,
        acp_agent_key=acp_agent_key,
        agent=agent,
        project_id=project_id,
        user_message=prompt_text,
        user_msg_id=state.user_msg_id,
    )
    await _persist_external_acp_completion(
        context,
        conversation_id=conversation_id,
        state=state,
        live_events=live_events,
        assistant_text=assistant_text,
        agent=agent,
        acp_agent_key=acp_agent_key,
    )


async def stream_agent_to_websocket_with_fresh_session(  # noqa: PLR0913
    context: MessageContext,
    conversation_id: str,
    user_message: str,
    project_id: str,
    preferred_language: str | None = None,
    attachment_ids: list[str] | None = None,
    file_metadata: list[dict[str, Any]] | None = None,
    forced_skill_name: str | None = None,
    app_model_context: dict[str, Any] | None = None,
    image_attachments: list[str] | None = None,
    agent_id: str | None = None,
    mentions: list[str] | None = None,
    client_message_id: str | None = None,
    client_payload_hash: str | None = None,
    execution_message_id: str | None = None,
    display_content: str | None = None,
) -> None:
    """Create a fresh DB-scoped agent service for the long-running stream."""
    async with context.fresh_db_context() as stream_context:
        await _stream_agent_with_scoped_session(
            stream_context=stream_context,
            conversation_id=conversation_id,
            user_message=user_message,
            display_content=display_content,
            project_id=project_id,
            preferred_language=preferred_language,
            attachment_ids=attachment_ids,
            file_metadata=file_metadata,
            forced_skill_name=forced_skill_name,
            app_model_context=app_model_context,
            image_attachments=image_attachments,
            agent_id=agent_id,
            mentions=mentions,
            client_message_id=client_message_id,
            client_payload_hash=client_payload_hash,
            execution_message_id=execution_message_id,
        )


async def _stream_agent_with_scoped_session(  # noqa: PLR0913
    *,
    stream_context: MessageContext,
    conversation_id: str,
    user_message: str,
    project_id: str,
    preferred_language: str | None,
    attachment_ids: list[str] | None,
    file_metadata: list[dict[str, Any]] | None,
    forced_skill_name: str | None,
    app_model_context: dict[str, Any] | None,
    image_attachments: list[str] | None,
    agent_id: str | None,
    mentions: list[str] | None,
    client_message_id: str | None,
    client_payload_hash: str | None,
    execution_message_id: str | None,
    display_content: str | None = None,
) -> None:
    """Run one admitted turn inside its already-pinned generation and DB scope."""
    client_turn_claimed = False
    if client_message_id is not None:
        if client_payload_hash is None or execution_message_id is None:
            raise ValueError("Client turn authority is incomplete")
        from src.infrastructure.adapters.secondary.persistence.sql_agent_client_turn_repository import (
            SqlAgentClientTurnRepository,
        )

        turn_repo = SqlAgentClientTurnRepository(stream_context.db)
        client_turn_claimed = await turn_repo.try_start(
            conversation_id=conversation_id,
            client_message_id=client_message_id,
            payload_hash=client_payload_hash,
        )
        if not client_turn_claimed:
            return

    try:
        await stream_agent_to_websocket(
            context=stream_context,
            conversation_id=conversation_id,
            user_message=user_message,
            display_content=display_content,
            project_id=project_id,
            preferred_language=preferred_language,
            attachment_ids=attachment_ids,
            file_metadata=file_metadata,
            forced_skill_name=forced_skill_name,
            app_model_context=_sanitize_client_app_model_context(app_model_context),
            image_attachments=image_attachments,
            agent_id=agent_id,
            mentions=mentions,
            execution_message_id=execution_message_id,
        )
    finally:
        # If setup failed before the user event commit, roll back the
        # uncommitted ACCEPTED -> STARTED CAS so a replay can safely retry.
        if client_turn_claimed and stream_context.db.in_transaction():
            await stream_context.db.rollback()


_DISCONNECT_BEFORE_START = "client_disconnected_before_start"


async def _close_unstarted_turn_after_disconnect(
    *,
    tenant_id: str,
    project_id: str,
    conversation_id: str,
    run_id: str | None,
) -> None:
    """Terminalize a queued chat run whose worker never started.

    Disconnect cancels only this socket's bridge task. A run that already
    reached ``running`` keeps its worker and is reattached by subscribe.
    """
    if not run_id:
        return
    from src.infrastructure.adapters.secondary.persistence.database import async_session_factory
    from src.infrastructure.adapters.secondary.persistence.sql_agent_run_authority import (
        fail_unstarted_chat_authority,
    )

    try:
        async with async_session_factory() as session:
            closed = await fail_unstarted_chat_authority(
                session,
                run_id=run_id,
                tenant_id=tenant_id,
                project_id=project_id,
                conversation_id=conversation_id,
                cause=_DISCONNECT_BEFORE_START,
            )
    except Exception:
        logger.warning(
            "[WS] Failed to close unstarted chat run %s after disconnect",
            run_id,
            exc_info=True,
        )
        return
    if closed:
        logger.info(
            "[WS] Closed unstarted chat run %s after disconnect for conversation %s",
            run_id,
            conversation_id,
        )


async def stream_agent_to_websocket(  # noqa: PLR0913
    context: MessageContext,
    conversation_id: str,
    user_message: str,
    project_id: str,
    preferred_language: str | None = None,
    attachment_ids: list[str] | None = None,
    file_metadata: list[dict[str, Any]] | None = None,
    forced_skill_name: str | None = None,
    app_model_context: dict[str, Any] | None = None,
    image_attachments: list[str] | None = None,
    agent_id: str | None = None,
    mentions: list[str] | None = None,
    execution_message_id: str | None = None,
    display_content: str | None = None,
) -> None:
    """Pin one WebSocket agent turn before consuming its complete async stream."""
    turn_id = execution_message_id or str(uuid.uuid4())
    manager = context.connection_manager
    try:
        reservation = await acquire_scoped_chat_turn_v2(
            context, conversation_id=conversation_id, project_id=project_id
        )
        async with pin_scoped_agent_turn_operation_v2(
            reservation,
            operation_id=f"agent-turn:{turn_id}",
            tenant_id=context.tenant_id,
            project_id=project_id,
            session_id=conversation_id,
            services={
                OPERATION_DB_SESSION_SERVICE_V2: context.db,
                OPERATION_IDENTITY_SERVICE_V2: {
                    "tenant_id": context.tenant_id,
                    "user_id": context.user_id,
                    "project_id": project_id,
                },
                OPERATION_METADATA_SERVICE_V2: {
                    "kind": "agent-turn",
                    "channel": "websocket",
                    "conversation_id": conversation_id,
                    "execution_message_id": execution_message_id,
                },
            },
        ):
            await _stream_agent_to_websocket_pinned(
                context=context,
                conversation_id=conversation_id,
                user_message=user_message,
                display_content=display_content,
                project_id=project_id,
                preferred_language=preferred_language,
                attachment_ids=attachment_ids,
                file_metadata=file_metadata,
                forced_skill_name=forced_skill_name,
                app_model_context=app_model_context,
                image_attachments=image_attachments,
                agent_id=agent_id,
                mentions=mentions,
                execution_message_id=execution_message_id,
            )
    except asyncio.CancelledError:
        logger.info("[WS] Stream cancelled for conversation %s", conversation_id)
        await _close_unstarted_turn_after_disconnect(
            tenant_id=context.tenant_id,
            project_id=project_id,
            conversation_id=conversation_id,
            run_id=turn_id,
        )
    except Exception as exc:
        logger.error("[WS] Error admitting websocket stream: %s", exc, exc_info=True)
        from src.infrastructure.adapters.primary.web.websocket.chat_admission_error import (
            persist_chat_admission_error,
        )

        error_data: dict[str, Any] = _agent_turn_error_data(exc)
        try:
            error_data = await persist_chat_admission_error(
                user_id=context.user_id,
                tenant_id=context.tenant_id,
                project_id=project_id,
                conversation_id=conversation_id,
                message_id=turn_id,
                data=_agent_turn_error_data(exc),
            )
        except Exception:
            logger.warning("[WS] Failed to persist admission error", exc_info=True)
        error_event = {
            "type": "error",
            "conversation_id": conversation_id,
            "data": error_data,
        }
        if error_data.get("run_id") == turn_id and error_data.get("status") == "failed":
            await manager.broadcast_to_conversation(conversation_id, error_event)
        else:
            await manager.send_to_session(context.session_id, error_event)


async def _stream_agent_to_websocket_pinned(  # noqa: PLR0913
    context: MessageContext,
    conversation_id: str,
    user_message: str,
    project_id: str,
    preferred_language: str | None = None,
    attachment_ids: list[str] | None = None,
    file_metadata: list[dict[str, Any]] | None = None,
    forced_skill_name: str | None = None,
    app_model_context: dict[str, Any] | None = None,
    image_attachments: list[str] | None = None,
    agent_id: str | None = None,
    mentions: list[str] | None = None,
    execution_message_id: str | None = None,
    display_content: str | None = None,
) -> None:
    """
    Stream agent events to WebSocket inside an already-pinned operation.

    Events are broadcast to ALL sessions subscribed to this conversation,
    allowing multiple browser tabs to receive the same messages in real-time.
    """
    manager = context.connection_manager
    event_count = 0

    try:
        external_acp_backend = await _load_external_acp_backend(
            context,
            agent_id=agent_id,
            project_id=project_id,
        )
        if external_acp_backend is not None:
            agent, backend = external_acp_backend
            await _ensure_external_acp_chat_admin(context)
            if _has_external_acp_unsupported_payload(
                attachment_ids=attachment_ids,
                file_metadata=file_metadata,
                forced_skill_name=forced_skill_name,
                image_attachments=image_attachments,
                mentions=mentions,
            ):
                raise ValueError("External ACP agents support text prompts only")
            await _stream_external_acp_agent_definition(
                context=context,
                conversation_id=conversation_id,
                user_message=user_message,
                display_content=display_content,
                project_id=project_id,
                agent=agent,
                backend=backend,
                execution_message_id=execution_message_id,
            )
            return

        agent_service = await current_agent_turn_service_v2()
        agent_stream = cast(
            AsyncGenerator[dict[str, Any], None],
            agent_service.stream_chat_v2(
                conversation_id=conversation_id,
                user_message=user_message,
                display_content=display_content,
                project_id=project_id,
                user_id=context.user_id,
                tenant_id=context.tenant_id,
                preferred_language=preferred_language,
                attachment_ids=attachment_ids,
                file_metadata=file_metadata,
                forced_skill_name=forced_skill_name,
                app_model_context=_sanitize_client_app_model_context(app_model_context),
                image_attachments=image_attachments,
                agent_id=agent_id,
                mentions=mentions,
                api_auth_token=context.api_key,
                execution_message_id=execution_message_id,
            ),
        )
        execution_index = await _stream_execution_index(
            context.db,
            conversation_id=conversation_id,
        )
        async with contextlib.aclosing(agent_stream) as events:
            async for event in events:
                event_count += 1
                event_type = event.get("type", "unknown")
                event_data = event.get("data", {})

                logger.debug(
                    f"[WS Bridge] Event #{event_count}: type={event_type}, conv={conversation_id}"
                )

                # Check if session is still subscribed
                if not manager.is_subscribed(context.session_id, conversation_id):
                    logger.info(
                        f"[WS] Session {context.session_id[:8]}... unsubscribed, stopping stream"
                    )
                    break

                # Add conversation_id to event for routing
                ws_event = stamp_event_envelope(
                    {
                        "type": event.get("type"),
                        "conversation_id": conversation_id,
                        "data": event_data,
                        "run_id": execution_message_id,
                        "seq": event.get("id"),
                        "timestamp": event.get("timestamp", datetime.now(UTC).isoformat()),
                        "event_time_us": event.get("event_time_us"),
                        "event_counter": event.get("event_counter"),
                    },
                    execution_index,
                    execution_message_id,
                )

                # Broadcast to ALL sessions subscribed to this conversation
                await manager.broadcast_agent_stream_event(
                    conversation_id,
                    ws_event,
                    message_id=execution_message_id,
                )

    except asyncio.CancelledError:
        logger.info("[WS] Stream cancelled for conversation %s", conversation_id)
        await _close_unstarted_turn_after_disconnect(
            tenant_id=context.tenant_id,
            project_id=project_id,
            conversation_id=conversation_id,
            run_id=execution_message_id,
        )
    except Exception as e:
        logger.error(f"[WS] Error streaming to websocket: {e}", exc_info=True)
        # Send error only to the initiating session
        await manager.send_to_session(
            context.session_id,
            {
                "type": "error",
                "conversation_id": conversation_id,
                "data": _agent_turn_error_data(e),
            },
        )


async def stream_hitl_response_to_websocket(
    agent_service: AgentService,
    session_id: str,
    conversation_id: str,
    message_id: str | None = None,
    *,
    replay_from_db: bool = True,
    from_time_us: int | None = None,
    from_counter: int | None = None,
    authorize_delivery: Callable[[], Awaitable[None]] | None = None,
) -> None:
    """
    Stream agent events after HITL response to WebSocket.

    Called after a HITL response (clarification, decision, env_var)
    to continue streaming agent events to the frontend.
    """
    from src.infrastructure.adapters.primary.web.websocket.connection_manager import (
        get_connection_manager,
    )

    manager = get_connection_manager()
    event_count = 0
    execution_db = getattr(agent_service, "_db_session", None)
    execution_index = (
        await _stream_execution_index(execution_db, conversation_id=conversation_id)
        if execution_db is not None
        else ConversationExecutionIndex({})
    )

    try:
        logger.info(
            f"[WS HITL Bridge] Starting stream for conversation {conversation_id}, "
            f"message_id={message_id or 'ALL'}, replay_from_db={replay_from_db}, "
            f"from_time_us={from_time_us}, from_counter={from_counter}"
        )

        async for event in agent_service.connect_chat_stream(
            conversation_id=conversation_id,
            message_id=message_id,
            replay_from_db=replay_from_db,
            from_time_us=from_time_us,
            from_counter=from_counter,
        ):
            event_count += 1
            event_type = event.get("type", "unknown")
            event_data = event.get("data", {})

            # DEBUG: Log events
            if event_count <= 20:
                logger.warning(
                    f"[WS HITL Bridge] Event #{event_count}: type={event_type}, "
                    f"conv={conversation_id}"
                )

            # Check if session is still subscribed
            if not manager.is_subscribed(session_id, conversation_id):
                logger.info(f"[WS HITL] Session {session_id[:8]}... unsubscribed, stopping stream")
                break

            if authorize_delivery is not None:
                await authorize_delivery()
            # Authorization can await; subscription may have ended meanwhile.
            if not manager.is_subscribed(session_id, conversation_id):
                break
            # Add conversation_id to event for routing
            envelope = {
                "type": event_type,
                "conversation_id": conversation_id,
                "data": event_data,
                "seq": event.get("id"),
                "timestamp": event.get("timestamp", datetime.now(UTC).isoformat()),
                "event_time_us": event.get("event_time_us"),
                "event_counter": event.get("event_counter"),
            }
            ws_event = stamp_event_envelope(
                envelope,
                execution_index or ConversationExecutionIndex({}),
                message_id,
            )

            # This independently authorized recovery bridge owns only its socket.
            await manager.send_agent_stream_event(
                session_id,
                conversation_id,
                ws_event,
                message_id=message_id,
            )

            # HTTP HITL responses resume the same stream without creating a WS bridge.
            # Keep the authorized subscription alive across each pause; the manager
            # cancels it on unsubscribe, disconnect, or replacement by a new message.
            if event_type in ("complete", "error"):
                logger.info(f"[WS HITL Bridge] Stream completed: type={event_type}")
                break

    except asyncio.CancelledError:
        logger.info(f"[WS HITL] Stream cancelled for conversation {conversation_id}")
    except Exception as e:
        logger.error(f"[WS HITL] Error streaming to websocket: {e}", exc_info=True)
        await manager.send_to_session(
            session_id,
            {
                "type": "error",
                "conversation_id": conversation_id,
                "data": {"message": str(e)},
            },
        )
