"""Invoke only an authorized current run's pinned ReAct loop on the OCI-capable host."""

from __future__ import annotations

from dataclasses import dataclass
from typing import TYPE_CHECKING

from src.domain.model.plugins.generated_v2 import ScopeKindV2, ScopeV2
from src.host.packages.project_plugin_installation import ProjectPluginInstallationService
from src.host.packages.release_pin import AGENT_PACKAGE_PINS, AgentPackagePin
from src.infrastructure.adapters.primary.web.dependencies.plugin_scope_auth_v2 import (
    project_package_actor_can_execute,
)
from src.infrastructure.adapters.secondary.persistence.models import (
    AgentRunAuthorityModel,
    Conversation,
    User,
)
from src.infrastructure.adapters.secondary.persistence.project_plugin_installation import (
    AgentRunPackageSelection,
)
from src.infrastructure.agent.actor.signed_loop_relay import (
    SignedLoopCall,
    SignedLoopReply,
    relay_unavailable,
)
from src.infrastructure.plugins.v2.signed_optional_business_v2 import ScopeBindingV2

if TYPE_CHECKING:
    from collections.abc import Sequence

    from sqlalchemy.ext.asyncio import AsyncSession

    from src.domain.model.agent import Conversation as DomainConversation
    from src.infrastructure.agent.actor.types import ProjectChatRequest


@dataclass(frozen=True)
class HostSignedLoopRun:
    """Host-captured dispatch identity, never populated from relay messages."""

    tenant_id: str
    project_id: str
    conversation_id: str
    actor_id: str
    run_id: str
    message_id: str

    async def require_current(self, db: AsyncSession) -> int:
        run = await db.get(AgentRunAuthorityModel, self.run_id, populate_existing=True)
        if (
            run is None
            or (run.tenant_id, run.project_id, run.conversation_id, run.message_id)
            != (self.tenant_id, self.project_id, self.conversation_id, self.message_id)
            or run.status != "running"
            or run.run_kind != "chat"
            or run.execution_target != "cloud"
            or run.authorization_snapshot.get("source") != "chat_admission"
            or run.authorization_snapshot.get("cancellation_receipt")
        ):
            raise relay_unavailable()
        conversation = await db.get(Conversation, self.conversation_id, populate_existing=True)
        user = await db.get(User, self.actor_id, populate_existing=True)
        if (
            conversation is None
            or (conversation.tenant_id, conversation.project_id, conversation.user_id)
            != (self.tenant_id, self.project_id, self.actor_id)
            or user is None
            or not await project_package_actor_can_execute(
                db,
                current_user=user,
                requested_scope=ScopeV2(
                    kind=ScopeKindV2.PROJECT, tenant_id=self.tenant_id, project_id=self.project_id
                ),
            )
        ):
            raise relay_unavailable()
        return run.revision

    async def require_pin(self, db: AsyncSession, digest: str) -> AgentPackagePin:
        selection = await db.get(AgentRunPackageSelection, self.run_id, populate_existing=True)
        if selection is None:
            raise relay_unavailable()
        pins = AGENT_PACKAGE_PINS.validate_python(selection.releases)
        drivers = [pin for pin in pins if pin.drives_agent_loop]
        if len(drivers) != 1:
            raise relay_unavailable()
        pin = drivers[0]
        if (pin.tenant_id, pin.project_id, pin.digest) != (self.tenant_id, self.project_id, digest):
            raise relay_unavailable()
        return pin

    async def execute(
        self, db: AsyncSession, keys: Sequence[str], call: SignedLoopCall
    ) -> SignedLoopReply:
        revision = await self.require_current(db)
        pin = await self.require_pin(db, call.digest)
        service = ProjectPluginInstallationService(
            db,
            ScopeBindingV2(tenant_id=self.tenant_id, project_id=self.project_id),
            tuple(keys),
            actor_id=self.actor_id,
            run_id=self.run_id,
        )

        async def recheck() -> None:
            if (
                await self.require_current(db) != revision
                or await self.require_pin(db, call.digest) != pin
            ):
                raise relay_unavailable()

        package = await service.pinned_package(pin)
        if (
            package.worker is None
            or package.services.requires
            or package.contribution.storage is not None
            or not {"agent.loop.drive", "tools.execute"} <= package.approved_permissions
            or not any(
                tool.name == "react_loop"
                and tool.permissions == {"agent.loop.drive", "tools.execute"}
                for tool in package.contribution.tools
            )
        ):
            raise relay_unavailable()
        await recheck()
        result = await service.invoke_pinned_tool(
            pin,
            "react_loop",
            call.model_dump(exclude={"digest"}),
            wait_for_slot=True,
            check_access=recheck,
        )
        await recheck()
        await service.pinned_package(pin)
        return SignedLoopReply.model_validate(result)


async def relay_initial_ray_chat(
    actor: object, request: ProjectChatRequest, tenant_id: str, project_id: str
) -> None:
    """Service the same Ray actor's structural calls without adding a network listener."""
    import asyncio
    import logging
    import secrets
    from dataclasses import replace
    from typing import Any, cast

    from src.configuration.config import get_settings
    from src.infrastructure.adapters.secondary.persistence.database import async_session_factory
    from src.infrastructure.adapters.secondary.ray.client import await_ray
    from src.infrastructure.agent.actor.signed_loop_relay import SignedLoopDelivery
    from src.infrastructure.plugins.package_registry import load_plugin_trust_keys

    capability = secrets.token_hex(32)
    run = HostSignedLoopRun(
        tenant_id=tenant_id,
        project_id=project_id,
        conversation_id=request.conversation_id,
        actor_id=request.user_id,
        run_id=request.canonical_run_id or request.message_id,
        message_id=request.message_id,
    )
    keys = await asyncio.to_thread(
        load_plugin_trust_keys, get_settings().plugin_marketplace_trusted_key_files
    )

    async def bounded(ref: object) -> object:
        async with asyncio.timeout(20):
            return await await_ray(ref)

    remote = cast(Any, actor)
    await bounded(remote.chat.remote(replace(request, host_signed_loop_capability=capability)))
    expected_sequence = 1
    while True:
        response = await bounded(remote.take_host_signed_loop.remote(run.message_id, capability))
        if not isinstance(response, dict) or response.get("active") is not True:
            return
        raw = response.get("delivery")
        if raw is None:
            continue
        delivery = SignedLoopDelivery.model_validate(raw)
        if delivery.sequence != expected_sequence:
            raise relay_unavailable()
        expected_sequence += 1
        try:
            async with async_session_factory() as db:
                reply = await run.execute(db, keys, delivery.call)
        except Exception as exc:
            logging.getLogger(__name__).warning(
                "Host refused a signed Ray loop call for run %s (%s)",
                run.run_id,
                type(exc).__name__,
            )
            reply = SignedLoopReply()
        accepted = await bounded(
            remote.reply_host_signed_loop.remote(
                run.message_id, capability, delivery.sequence, reply.model_dump()
            )
        )
        if accepted is not True or reply.action is None:
            return


async def dispatch_ray_chat(
    actor: object, request: ProjectChatRequest, conversation: DomainConversation
) -> None:
    from typing import Any, cast

    from src.configuration.ray_config import get_ray_settings
    from src.infrastructure.adapters.secondary.ray.client import await_ray

    if (
        get_ray_settings().ray_host_signed_loop_enabled
        and request.plugin_generation is not None
        and request.parent_session_id is None
        and request.legacy_cron_admission is None
        and request.automation_run_id is None
        and (request.canonical_run_id or request.message_id) == request.message_id
    ):
        await relay_initial_ray_chat(
            actor, request, conversation.tenant_id, conversation.project_id
        )
    else:
        await await_ray(cast(Any, actor).chat.remote(request))
