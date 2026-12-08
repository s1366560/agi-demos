"""The Helm selection must approve every permission a standard archive requests."""

import json
from pathlib import Path

import pytest

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[4]
_SELECTION = _ROOT / "charts/memstack/files/standard-packages.json"
_CONTRIBUTIONS = {
    "memstack-agent": "plugins/business/agent/contributions.json",
    "memstack-knowledge": "plugins/business/knowledge/workers/graph_projection/contributions.json",
    "memstack-workspace": "plugins/business/workspace/contributions.json",
    "memstack-automation": "plugins/business/automation/contributions.json",
    "memstack-environments": "plugins/business/environments/contributions.json",
    "memstack-billing": "plugins/business/billing/contributions.json",
}


def _declared(document: dict[str, object]) -> set[str]:
    permissions: set[str] = set()
    for key in ("tools", "commands", "skills", "subagents", "ui"):
        for item in document.get(key) or []:
            permissions.update(item.get("permissions") or [])
    storage = document.get("storage")
    if isinstance(storage, dict):
        permissions.update(storage.get("permissions") or [])
    if document.get("pages"):
        permissions.add("ui.slot")
    return permissions


def test_standard_selection_covers_every_signed_contribution() -> None:
    selection = json.loads(_SELECTION.read_text(encoding="utf-8"))
    by_plugin = {row["plugin_id"]: set(row["permissions"]) for row in selection}
    assert set(by_plugin) == set(_CONTRIBUTIONS)
    for plugin_id, relative in _CONTRIBUTIONS.items():
        declared = _declared(json.loads((_ROOT / relative).read_text(encoding="utf-8")))
        assert declared <= by_plugin[plugin_id]
    knowledge = by_plugin["memstack-knowledge"]
    agent = by_plugin["memstack-agent"]
    assert "app.knowledge.communities.list" in knowledge
    assert {
        "app.agent.dashboard.read",
        "app.agent.dashboard.trace",
        "app.agent.dashboard.configure",
    } <= agent
