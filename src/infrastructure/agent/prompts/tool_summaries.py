"""
Tool presentation ordering.

Per ADR-0016 (aligned with DeepSeek Harness Guideline P.1), each tool owns
its complete model-visible description directly in its schema definition.
Centralized cross-module description overrides are retired (`TOOL_SUMMARIES`
remains empty so existing absence assertions verify that no central override
is active), while `TOOL_ORDER` provides deterministic presentation ordering.
"""

from __future__ import annotations

from collections.abc import Iterable, Sequence

# Retired centralized override table (kept empty for contract checks).
# Tools must declare their complete description on their own ToolInfo / class.
TOOL_SUMMARIES: dict[str, str] = {}

# ---------------------------------------------------------------------------
# TOOL_ORDER
# ---------------------------------------------------------------------------
# Defines the preferred presentation order of tools in the system prompt.
# Tools listed here appear first (in this order); tools not listed are
# appended in their original order after the ordered set.
#
# Rationale:
#  1. Task management first — the agent should always track its work
#  2. Memory / knowledge — understand context before acting
#  3. Terminal / desktop — primary execution tools
#  4. Web research — gather information when needed
#  5. Human interaction — ask only when necessary
#  6. Delegation — farm out specialized work
#  7. Skill / plugin — extend capabilities
#  8. Environment / MCP — infrastructure
# ---------------------------------------------------------------------------

TOOL_ORDER: list[str] = [
    # Task management
    "todoread",
    "todowrite",
    # Memory & knowledge
    "memory_search",
    "memory_get",
    "memory_create",
    # Execution
    "terminal",
    "desktop",
    # Web
    "web_search",
    "web_scrape",
    # System API
    "system_api",
    # Human interaction
    "clarification",
    "decision",
    # SubAgent delegation
    "delegate_to_subagent",
    "parallel_delegate_subagents",
    "subagents",
    # Sessions
    "sessions_spawn",
    "sessions_send",
    "sessions_list",
    "sessions_history",
    "sessions_wait",
    "sessions_ack",
    "sessions_timeline",
    "sessions_overview",
    "peer_sessions_list",
    "peer_sessions_history",
    "peer_sessions_send",
    # Skills & plugins
    "skill_loader",
    "skill_installer",
    "plugin_manager",
    # Environment
    "get_env_var",
    "request_env_var",
    "check_env_vars",
    # MCP
    "register_mcp_server",
]


def apply_tool_summaries(
    definitions: Iterable[object],
    summaries: dict[str, str] | None = None,
) -> None:
    """Apply enhanced descriptions from *summaries* to tool definitions in-place.

    Args:
        definitions: List of ToolDefinition objects (must have ``name`` and
            ``description`` attributes).
        summaries: Mapping of tool name to enhanced description.
            Defaults to :data:`TOOL_SUMMARIES`.
    """
    if summaries is None:
        summaries = TOOL_SUMMARIES

    for defn in definitions:
        name = getattr(defn, "name", None)
        if name and name in summaries:
            object.__setattr__(defn, "description", summaries[name])


def sort_by_tool_order(
    definitions: Sequence[object],
    order: list[str] | None = None,
) -> list[object]:
    """Return *definitions* sorted according to *order*.

    Tools whose name appears in *order* come first (in that order);
    remaining tools follow in their original order.

    Args:
        definitions: List of ToolDefinition objects (must have ``name``).
        order: Ordered list of tool names. Defaults to :data:`TOOL_ORDER`.

    Returns:
        A new list with the same elements, reordered.
    """
    if order is None:
        order = TOOL_ORDER

    rank: dict[str, int] = {name: idx for idx, name in enumerate(order)}
    sentinel = len(order)

    # Stable sort: tools in ``order`` come first (by rank), everything else
    # keeps its original relative order (all get the same ``sentinel`` key,
    # and Python's sort is stable).
    return sorted(
        definitions,
        key=lambda d: rank.get(getattr(d, "name", ""), sentinel),
    )
