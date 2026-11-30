"""The Helm selection must approve every permission the knowledge archive requests."""

import json
from pathlib import Path

import pytest

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[4]
_SELECTION = _ROOT / "charts/memstack/files/standard-packages.json"
_KNOWLEDGE = _ROOT / "plugins/business/knowledge/workers/graph_projection/contributions.json"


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


def test_standard_knowledge_selection_covers_the_signed_contribution() -> None:
    selection = json.loads(_SELECTION.read_text(encoding="utf-8"))
    knowledge = next(row for row in selection if row["plugin_id"] == "memstack-knowledge")
    approved = set(knowledge["permissions"])
    declared = _declared(json.loads(_KNOWLEDGE.read_text(encoding="utf-8")))
    assert "app.knowledge.communities.list" in approved
    assert declared <= approved
