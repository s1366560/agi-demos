"""Transcript projection for the signed workbench. Rows are filtered in the guest."""

from __future__ import annotations

import base64
from typing import Any, Literal

from pydantic import Field

from plugins.business.agent.backend.attachment_parts import AttachmentUpload, Identifier
from plugins.business.agent.backend.chat_operations import (
    ConversationInput,
    History,
    Turn,
    _canonical,
    _canonical_http,
    _Input,
    _own_conversation,
    _turn,
)
from plugins.business.agent.guest.binding import (
    CommandContext,
    CommandError,
    Progress,
    bound,
    current,
)


class Answer(ConversationInput):
    request_id: Identifier = Field(pattern=r"^[A-Za-z0-9_-]{1,128}$")
    hitl_type: Literal["clarification", "decision", "permission", "a2ui_action", "env_var"]
    expected_revision: int = Field(ge=1)
    idempotency_key: str = Field(pattern=r"^[A-Za-z0-9_-]{1,128}$")
    response_data: dict[str, Any]


async def _visible_request(
    _ctx: CommandContext, conversation_id: str, request_id: str
) -> dict[str, Any] | None:
    if not bound():
        return None
    return await current().hitl(conversation_id, request_id)


async def respond(
    ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    answer = Answer.model_validate(payload)
    await _own_conversation(ctx, answer.conversation_id)
    visible = await _visible_request(ctx, answer.conversation_id, answer.request_id)
    if visible is None:
        raise CommandError("forbidden", "Request unavailable to this package")
    body = answer.model_dump(exclude={"conversation_id"})
    result = await _canonical(ctx, "POST", "hitl/respond", body={**body, "contract_version": 2})
    return {key: result[key] for key in ("success", "authority_revision") if key in result}


class TimelineReview(History):
    view: Literal["workbench", "attachments", "artifact"] = "workbench"
    # The file of the `artifact` view, as the timeline names it.
    artifact_id: str | None = Field(default=None, pattern=r"^[A-Za-z0-9_-]{1,128}$")


ROW_KEYS = ("id", "type", "timestamp", "eventTimeUs", "eventCounter")
TOOL_KEYS = (
    "execution_id",
    "call_id",
    "message_id",
    "toolName",
    "toolInput",
    "toolOutput",
    "isError",
    "execution",
)
PERMISSION_KEYS = (
    "requestId",
    "toolName",
    "action",
    "resource",
    "reason",
    "description",
    "riskLevel",
    "answered",
    "granted",
    "autoApproved",
    "auto_approved",
)
CARD_KEYS = {
    "permission_asked": (*PERMISSION_KEYS, "expiresAt", "createdAt"),
    "permission_requested": (*PERMISSION_KEYS, "expiresAt", "createdAt"),
    "permission_replied": ("requestId", "granted", "autoApproved", "auto_approved"),
    "permission_granted": ("requestId", "granted", "autoApproved", "auto_approved"),
    "clarification_asked": (
        "requestId",
        "question",
        "clarificationType",
        "options",
        "allowCustom",
        "answered",
        "answer",
        "expiresAt",
        "createdAt",
    ),
    "clarification_answered": ("requestId", "answer"),
    "decision_asked": (
        "requestId",
        "question",
        "decisionType",
        "options",
        "allowCustom",
        "defaultOption",
        "selectionMode",
        "maxSelections",
        "answered",
        "decision",
        "expiresAt",
        "createdAt",
    ),
    "decision_answered": ("requestId", "decision"),
    "env_var_requested": (
        "requestId",
        "toolName",
        "fields",
        "message",
        "answered",
        "providedVariables",
        "expiresAt",
        "createdAt",
    ),
    "env_var_provided": ("requestId", "toolName", "variableNames"),
}
ERROR_KEYS = ("message", "code")
# What the card of a file the agent produced reads. Its address is signed again
# by the artifact view; the card asks that view for a new one.
ARTIFACT_KEYS = (
    "artifactId",
    "filename",
    "mimeType",
    "category",
    "sizeBytes",
    "url",
    "previewUrl",
    "sourceTool",
    "error",
)
# A picture is shown inside the page. Larger files are opened by their address.
PREVIEW_IMAGE_BYTES = 1_048_576
# A document comes as the text it holds, to be read and edited on the canvas.
PREVIEW_TEXT_BYTES = 524_288
BINARY_TYPES = frozenset(
    {
        "application/pdf",
        "application/zip",
        "application/x-tar",
        "application/gzip",
        "application/x-gzip",
        "application/octet-stream",
        "application/wasm",
        "application/x-7z-compressed",
        "application/vnd.rar",
        "application/sqlite3",
    }
)
# What the canvas reads from a block: the language of a file, and an A2UI surface.
BLOCK_METADATA_KEYS = ("language", "mime_type", "surface_id", "hitl_request_id")
RECALLED_KEYS = ("content", "score", "source", "category")
MEMORY_KEYS = {
    "memory_recalled": ("memories", "count", "searchMs"),
    "memory_captured": ("capturedCount", "categories"),
}


def timeline_attachments(rows: list[dict[str, Any]]) -> dict[str, list[dict[str, Any]]]:
    files = {}
    for row in rows:
        if row.get("type") != "user_message":
            continue
        entries = (row.get("metadata") or {}).get("fileMetadata")
        if isinstance(entries, list):
            files[row["id"]] = [
                {key: file[key] for key in ("filename", "mime_type", "size_bytes")}
                for file in entries
                if isinstance(file, dict)
                and isinstance(file.get("filename"), str)
                and isinstance(file.get("mime_type"), str)
                and isinstance(file.get("size_bytes"), int)
            ]
    return files


def transcript_event(row: dict[str, Any]) -> dict[str, Any]:
    kind = row.get("type")
    if kind == "canvas_updated":
        block: dict[str, Any] = row.get("block") or {}
        metadata = block.get("metadata")
        return {
            **{key: row[key] for key in ROW_KEYS if key in row},
            "action": row["action"],
            "block_id": row["block_id"],
            "block": {
                key: block[key] for key in ("id", "title", "block_type", "content") if key in block
            }
            | (
                {}
                if not isinstance(metadata, dict)
                else {
                    "metadata": {
                        key: metadata[key] for key in BLOCK_METADATA_KEYS if key in metadata
                    }
                }
            ),
        }
    keys: tuple[str, ...]
    if kind in {"act", "observe"}:
        keys = TOOL_KEYS
    elif kind in CARD_KEYS:
        keys = CARD_KEYS[kind]
    elif kind == "error":
        keys = ERROR_KEYS
    elif kind == "artifact_created":
        keys = ARTIFACT_KEYS
    elif kind in MEMORY_KEYS:
        keys = MEMORY_KEYS[kind]
    else:
        keys = ()
    projected = {key: row[key] for key in (*ROW_KEYS, *keys) if key in row}
    if kind == "act":
        source = (row.get("metadata") or {}).get("sourceEventType")
        if isinstance(source, str):
            projected["metadata"] = {"sourceEventType": source}
    if isinstance(projected.get("memories"), list):
        projected["memories"] = [
            {key: memory[key] for key in RECALLED_KEYS if key in memory}
            for memory in projected["memories"]
            if isinstance(memory, dict)
        ]
    return projected


async def canonical_bytes(_ctx: CommandContext, path: str) -> tuple[str, bytes]:
    """Bytes the application serves at a path, with their type."""
    payload = await current().http_bytes(path)
    encoded = payload.get("content_base64")
    content_type = payload.get("content_type")
    return (
        content_type if isinstance(content_type, str) else "",
        base64.b64decode(encoded if isinstance(encoded, str) else ""),
    )


async def artifact(ctx: CommandContext, conversation_id: str, artifact_id: str) -> dict[str, Any]:
    """A file the agent produced, as the page can show it.

    The address is signed again. A small picture and the text of a document come
    with it; the page decides what to make of the type and the bytes.
    """
    base = f"/api/v1/artifacts/{artifact_id}"
    row = await _canonical_http(ctx, "GET", base)
    project_id = getattr(getattr(ctx, "scope", None), "project_id", None)
    if row.get("conversation_id") != conversation_id or row.get("project_id") != project_id:
        raise CommandError("forbidden", "Artifact unavailable for this conversation")
    result: dict[str, Any] = {"id": artifact_id, "status": row.get("status")}
    if row.get("status") != "ready":
        return result
    result["url"] = (await _canonical_http(ctx, "POST", base + "/refresh-url"))["url"]
    mime = str(row.get("mime_type") or "")
    size = row.get("size_bytes") or 0
    if mime.startswith("image/"):
        if size <= PREVIEW_IMAGE_BYTES:
            content_type, content = await canonical_bytes(ctx, base + "/content/bytes")
            if content and content_type.startswith("image/"):
                result["preview"] = (
                    f"data:{content_type};base64,{base64.b64encode(content).decode('ascii')}"
                )
        return result
    if (
        size <= PREVIEW_TEXT_BYTES
        and not mime.startswith(("video/", "audio/", "font/"))
        and mime not in BINARY_TYPES
        and not mime.startswith("application/vnd.openxmlformats")
    ):
        content_type, content = await canonical_bytes(ctx, base + "/content/bytes")
        result["mime_type"] = content_type or mime
        result["content"] = content.decode("utf-8", errors="replace")
    return result


async def interactions(
    ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    data = TimelineReview.model_validate(payload)
    await _own_conversation(ctx, data.conversation_id)
    if data.view == "artifact":
        if data.artifact_id is None:
            raise CommandError("page_request_invalid", "No file was named")
        return {"artifact": await artifact(ctx, data.conversation_id, data.artifact_id)}
    base = f"conversations/{data.conversation_id}"
    query = data.model_dump(exclude={"conversation_id", "view"}, exclude_none=True)
    timeline = await _canonical(ctx, "GET", base + "/messages", query=query)
    if data.view == "attachments":
        return {"attachments": timeline_attachments(timeline["timeline"])}
    pending = await _canonical(ctx, "GET", "hitl/" + base + "/pending")
    rows = [transcript_event(row) for row in timeline["timeline"]]
    requests = []
    for item in pending["requests"]:
        if item.get("native_binding") or item["request_type"] not in {
            "permission",
            "decision",
            "clarification",
            "a2ui_action",
            "env_var",
        }:
            continue
        meta = item.get("metadata") or {}
        fields = {
            key: meta[key]
            for key in (
                "allow_custom",
                "selection_mode",
                "max_selections",
                "decision_type",
                "clarification_type",
                "tool_name",
                "risk_level",
                "block_id",
                "description",
            )
            if key in meta
        }
        requests.append(
            {
                **fields,
                **{
                    key: item[key]
                    for key in (
                        "id",
                        "request_type",
                        "question",
                        "options",
                        "created_at",
                        "expires_at",
                        "authority_revision",
                    )
                    if key in item
                },
            }
        )
    return {"events": rows, "requests": requests}


class CanvasFiles(_Input):
    view: Literal["sandbox", "read", "artifacts"]
    # The file of the `read` view, inside the workspace of the project sandbox.
    path: str | None = Field(default=None, min_length=1, max_length=1024)


# The file browser asks the project sandbox to name its workspace, or to read one file.
# The tools are fixed here; the page names none.
SANDBOX_LISTING: dict[str, Any] = {
    "tool_name": "glob",
    "arguments": {"pattern": "**/*", "path": "/workspace", "max_results": 500},
    "timeout": 30,
}
SANDBOX_READ_LINES = 50000


def inside_workspace(path: str) -> bool:
    """Whether a path names a file below the workspace, without leaving it."""
    return (
        path.startswith("/workspace/")
        and all(part not in ("", ".", "..") for part in path.split("/")[1:])
        and "\\" not in path
        and not any(ord(char) < 32 or ord(char) == 127 for char in path)
    )


async def canvas_files(
    ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    """Files of the project sandbox, one of them, or files the agent produced."""
    data = CanvasFiles.model_validate(payload)
    if data.view == "artifacts":
        result = await _canonical_http(ctx, "GET", "/api/v1/artifacts", query={"limit": 500})
        return {
            "artifacts": [
                {
                    key: row[key]
                    for key in (
                        "id",
                        "filename",
                        "mime_type",
                        "category",
                        "size_bytes",
                        "status",
                        "source_path",
                    )
                    if key in row
                }
                for row in result.get("artifacts") or []
                if isinstance(row, dict)
            ]
        }
    if data.view == "read":
        if data.path is None or not inside_workspace(data.path):
            raise CommandError("page_request_invalid", "Not a file of the workspace")
        request: dict[str, Any] = {
            "tool_name": "read",
            "arguments": {
                "file_path": data.path,
                "offset": 0,
                "limit": SANDBOX_READ_LINES,
                "raw": True,
            },
            "timeout": 30,
        }
    else:
        request = SANDBOX_LISTING
    result = await _canonical(ctx, "POST", "sandbox/execute", project_route=True, body=request)
    text = "\n".join(
        item["text"]
        for item in result.get("content") or []
        if isinstance(item, dict) and isinstance(item.get("text"), str)
    )
    return {"content": text, "is_error": result.get("is_error") is True}


async def upload(
    _ctx: CommandContext, payload: dict[str, Any], _progress: Progress | None
) -> dict[str, Any]:
    if "action" not in payload:
        AttachmentUpload.model_validate(payload)
    return await current().attachment(payload)


class AttachedTurn(Turn):
    attachment_ids: list[str] = Field(min_length=1, max_length=10)


async def attached_turn(
    ctx: CommandContext, payload: dict[str, Any], progress: Progress | None
) -> dict[str, Any]:
    data = AttachedTurn.model_validate(payload)
    await _own_conversation(ctx, data.conversation_id)
    files = (
        await current().attachment_files(data.conversation_id, list(data.attachment_ids))
        if bound()
        else {}
    )
    if set(files) != set(data.attachment_ids):
        raise CommandError("forbidden", "Attachment unavailable for this conversation")
    return await _turn(
        ctx,
        Turn.model_validate(data.model_dump(exclude={"attachment_ids"})),
        progress,
        [files[id_] for id_ in dict.fromkeys(data.attachment_ids)],
    )


WORKBENCH_OPERATIONS: dict[str, Any] = {}
