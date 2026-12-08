"""Verify Alembic migration d4e8b1c7a902 stays aligned with Rust Postgres DDL."""

from __future__ import annotations

import importlib.util
import re
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[3]
MIGRATION_PATH = (
    REPO_ROOT / "alembic" / "versions" / "d4e8b1c7a902_add_agistack_harness_v2_tables.py"
)
RUST_SQL_DIR = REPO_ROOT / "agi-stack" / "crates" / "adapters-postgres" / "sql"
CANONICAL_SQL_FILES = (
    "session_surface_v1.sql",
    "spill_v1.sql",
    "spill_reservations_v1.sql",
    "agent_inbox_v1.sql",
)


def _normalize_sql(sql: str) -> str:
    no_comments = "\n".join(
        line for line in sql.splitlines() if not line.lstrip().startswith("--")
    )
    collapsed = re.sub(r"\s+", " ", no_comments).strip().rstrip(";")
    return re.sub(r"CREATE TABLE IF NOT EXISTS ", "CREATE TABLE ", collapsed)


def _load_migration_module():
    spec = importlib.util.spec_from_file_location("mig_d4e8b1c7a902", MIGRATION_PATH)
    assert spec is not None and spec.loader is not None
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


@pytest.mark.unit
def test_harness_v2_migration_matches_rust_postgres_sql_sources() -> None:
    module = _load_migration_module()
    assert module.revision == "d4e8b1c7a902"
    assert module.down_revision == "c2f416e17ffe"

    expected_statements: list[str] = []
    expected_tables: list[str] = []
    for filename in CANONICAL_SQL_FILES:
        raw = (RUST_SQL_DIR / filename).read_text(encoding="utf-8")
        no_comments = "\n".join(
            line for line in raw.splitlines() if not line.lstrip().startswith("--")
        )
        for chunk in no_comments.split(";"):
            normalized = _normalize_sql(chunk)
            if not normalized:
                continue
            expected_statements.append(normalized)
            match = re.match(r"CREATE TABLE (public\.[a-z0-9_]+)\s*\(", normalized)
            assert match is not None, f"unexpected DDL in {filename}: {normalized}"
            expected_tables.append(match.group(1))

    actual_statements = [_normalize_sql(stmt) for stmt in module.UPGRADE_STATEMENTS]
    assert actual_statements == expected_statements
    assert list(module.DOWNGRADE_TABLES) == list(reversed(expected_tables))


@pytest.mark.unit
def test_harness_v2_migration_upgrade_and_downgrade_dispatch(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    module = _load_migration_module()
    executed: list[str] = []
    monkeypatch.setattr(module.op, "execute", executed.append)

    module.upgrade()
    assert len(executed) == 8
    assert all("CREATE TABLE IF NOT EXISTS public.agistack_" in sql for sql in executed)

    executed.clear()
    module.downgrade()
    assert len(executed) == 8
    assert all(sql.startswith("DROP TABLE IF EXISTS public.agistack_") for sql in executed)
