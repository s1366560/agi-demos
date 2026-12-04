"""Check mode reports aggregated artifact drift without aborting later output checks."""

from __future__ import annotations

from pathlib import Path
from typing import Any

import pytest

import scripts.generate_plugin_protocol_v2 as generator
import scripts.refresh_plugin_artifacts_v2 as refresh

_DRIFT = "artifact digest drift in 2 module(s):\nmodule builtin://first\nmodule builtin://second"


def _raise_drift(
    _root: Path, _directory: Path, _refs: frozenset[str], *, check: bool
) -> list[dict[str, object]]:
    raise ValueError(_DRIFT)


def test_check_mode_collects_drift_instead_of_raising(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    monkeypatch.setattr(refresh, "refresh_declared_artifacts_v2", _raise_drift)

    changes, failures = generator._refresh_or_report_drift(True, frozenset())

    assert changes == []
    assert failures == [_DRIFT]


def test_refresh_mode_still_fails_closed_on_drift(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.setattr(refresh, "refresh_declared_artifacts_v2", _raise_drift)

    with pytest.raises(ValueError, match="artifact digest drift"):
        generator._refresh_or_report_drift(False, frozenset())


def test_clean_refresh_returns_changes_without_failures(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    recorded: dict[str, Any] = {}

    def fake_refresh(
        root: Path, directory: Path, refs: frozenset[str], *, check: bool
    ) -> list[dict[str, object]]:
        recorded.update(root=root, directory=directory, refs=refs, check=check)
        return [{"module_ref": "builtin://example"}]

    monkeypatch.setattr(refresh, "refresh_declared_artifacts_v2", fake_refresh)

    changes, failures = generator._refresh_or_report_drift(False, frozenset({"builtin://example"}))

    assert changes == [{"module_ref": "builtin://example"}]
    assert failures == []
    assert recorded["refs"] == frozenset({"builtin://example"})
    assert recorded["check"] is False
