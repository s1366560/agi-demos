"""Project context shown by the signed workbench."""

from __future__ import annotations

from typing import Any, Literal

from pydantic import BaseModel, Field

from plugins.business.agent.backend.chat_operations import (
    ConversationInput,
    _canonical,
    _Input,
    _own_conversation,
    visible_skills,
)
from plugins.business.agent.backend.lifecycle_control import snapshot
from plugins.business.agent.guest.binding import CommandContext, Progress, current
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError


class Context(_Input):
    view: Literal[
        "stats", "trending", "recent-skills", "templates", "commands", "lifecycle", "sandbox"
    ]
    limit: int | None = Field(default=None, ge=1, le=20)


class ConversationView(ConversationInput):
    view: Literal["tasks", "context-window"]


async def _conversation_view(ctx: CommandContext, item: ConversationView) -> dict[str, Any]:
    await _own_conversation(ctx, item.conversation_id)
    if item.view == "context-window":
        return await _canonical(ctx, "GET", f"conversations/{item.conversation_id}/context-status")
    result = await _canonical(ctx, "GET", f"plan/tasks/{item.conversation_id}")
    return {"tasks": result["tasks"], "total_count": result["total_count"]}


async def project_sandbox(ctx: CommandContext) -> dict[str, Any]:
    """The sandbox of the project, for the status bar of the original workbench."""
    try:
        sandbox = await _canonical(ctx, "GET", "sandbox", project_route=True)
    except OptionalBusinessError as error:
        if error.code == "page_not_found":
            return {"sandbox": None}
        raise
    return {"sandbox": {key: sandbox[key] for key in ("status", "is_healthy") if key in sandbox}}


async def project_context(
    ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    if payload.get("view") in ("tasks", "context-window"):
        return await _conversation_view(ctx, ConversationView.model_validate(payload))
    query = Context.model_validate(payload)
    if query.view == "lifecycle":
        return await snapshot(ctx)
    if query.view == "sandbox":
        return await project_sandbox(ctx)
    if query.view == "commands":
        commands = await _canonical(ctx, "GET", "commands")
        skills = await visible_skills(ctx, limit=query.limit or 50)
        return {
            "commands": [
                {key: item[key] for key in ("name", "description", "category")}
                for item in commands["commands"]
            ],
            "skills": skills,
        }
    if query.view == "templates":
        return {"templates": await current().templates(query.limit or 50)}
    result = await _canonical(
        ctx,
        "GET",
        query.view,
        project_route=True,
        query={"limit": query.limit} if query.limit else None,
    )
    if query.view == "stats":
        shown = (
            "memory_count",
            "conversation_count",
            "node_count",
            "member_count",
            "active_nodes",
            "storage_used",
            "storage_limit",
        )
        picked = {key: result[key] for key in shown}
    else:
        key = "entities" if query.view == "trending" else "skills"
        picked = {key: result[key]}
    return picked


class TemplateSave(BaseModel):
    title: str = Field(min_length=1, max_length=200)
    content: str = Field(min_length=1, max_length=200_000)
    category: Literal["general", "analysis", "code", "writing"] = "general"


async def save_template(
    ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    """Keep an answer as a prompt template of the project, as the original workbench does."""
    data = TemplateSave.model_validate(payload)
    template = await _canonical(
        ctx,
        "POST",
        "templates",
        query={"tenant_id": ctx.scope.tenant_id},
        body={**data.model_dump(), "project_id": ctx.scope.project_id},
    )
    return {key: template[key] for key in ("id", "title", "category")}
