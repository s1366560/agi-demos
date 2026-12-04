"""Tests for processor message normalization helpers."""

from dataclasses import dataclass

import pytest

from plugins.business.agent.engine.processor import message_utils
from plugins.business.agent.engine.processor.message_utils import (
    is_protocol_recovery_todo,
    resolve_tool_category,
    sanitize_tool_call_messages,
)


@dataclass
class _DummyTool:
    description: str
    category: str | None = None
    _tool_instance: object | None = None


@pytest.mark.unit
def test_sanitize_tool_call_messages_drops_orphan_tool_result() -> None:
    messages = [
        {"role": "user", "content": "start"},
        {"role": "tool", "tool_call_id": "missing", "content": "orphaned"},
        {"role": "assistant", "content": "continue"},
    ]

    sanitized = sanitize_tool_call_messages(messages)

    assert [message["role"] for message in sanitized] == ["user", "assistant"]
    assert all(message.get("tool_call_id") != "missing" for message in sanitized)


@pytest.mark.unit
def test_sanitize_tool_call_messages_keeps_adjacent_tool_pair() -> None:
    messages = [
        {
            "role": "assistant",
            "content": None,
            "tool_calls": [
                {
                    "id": "call-1",
                    "type": "function",
                    "function": {"name": "read", "arguments": "{}"},
                }
            ],
        },
        {"role": "tool", "tool_call_id": "call-1", "content": "ok"},
        {"role": "system", "content": "runtime guidance"},
    ]

    sanitized = sanitize_tool_call_messages(messages)

    assert sanitized == messages


@pytest.mark.unit
def test_sanitize_tool_call_messages_drops_non_adjacent_tool_result() -> None:
    messages = [
        {
            "role": "assistant",
            "content": None,
            "tool_calls": [
                {
                    "id": "call-1",
                    "type": "function",
                    "function": {"name": "read", "arguments": "{}"},
                }
            ],
        },
        {"role": "system", "content": "runtime guidance"},
        {"role": "tool", "tool_call_id": "call-1", "content": "late result"},
    ]

    sanitized = sanitize_tool_call_messages(messages)

    assert sanitized == [
        {"role": "assistant", "content": ""},
        {"role": "system", "content": "runtime guidance"},
    ]


@pytest.mark.unit
def test_resolve_tool_category_reads_static_metadata_not_description_keywords() -> None:
    assert not hasattr(message_utils, "classify_tool_by_description")
    assert not hasattr(message_utils, "_TOOL_CATEGORY_RULES")

    # Even when description contains search/web/memory/python keywords, no heuristic runs.
    unclassified = _DummyTool(
        description="Search web pages, query memory graph, and execute python code"
    )
    assert resolve_tool_category(unclassified) == "general"

    declared = _DummyTool(description="Opaque tool", category="  filesystem  ")
    assert resolve_tool_category(declared) == "filesystem"

    wrapped = _DummyTool(
        description="Wrapper",
        category="",
        _tool_instance=_DummyTool(description="Inner", category="sandbox"),
    )
    assert resolve_tool_category(wrapped) == "sandbox"


@pytest.mark.unit
def test_is_protocol_recovery_todo_prefers_structured_markers() -> None:
    assert is_protocol_recovery_todo({"content": "Normal task", "kind": "protocol_recovery"})
    assert is_protocol_recovery_todo(
        {"content": "Normal task", "evidence_refs": ["protocol_recovery"]}
    )
    assert not is_protocol_recovery_todo({"content": "Normal task", "evidence_refs": ["other"]})


@pytest.mark.unit
def test_recovery_title_alone_cannot_mark_a_task_as_recovery() -> None:
    assert not is_protocol_recovery_todo({"content": "Protocol recovery: historical text"})
