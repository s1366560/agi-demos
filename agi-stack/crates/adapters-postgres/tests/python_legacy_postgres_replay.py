"""Seed the real ORM event table in the disposable legacy replay fixture."""

import asyncio
import json
import os
from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import pytest
from sqlalchemy import insert, text

from src.configuration.config import Settings
from src.infrastructure.adapters.secondary.persistence.models import AgentExecutionEvent
from src.infrastructure.plugins.v2.legacy_session_archive import capture_legacy_session_archive
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.session_event_log import SessionEventLogServiceV2


async def verify_fixture() -> None:
    # Load the actual store only after supplying fixture-only dotenv settings.
    from src.infrastructure.adapters.secondary.persistence.database import engine
    from src.infrastructure.plugins.v2.session_event_log_store import (
        SqlSessionEventLogStoreV2,
    )

    fixture = json.loads(Path("agi-stack/docs/contracts/session-append-replay-v1.json").read_text())
    async with engine.begin() as connection:
        assert await connection.scalar(text("SELECT current_database()")) == (
            "agistack_legacy_replay_fixture"
        )
        # A minimal parent for the actual ORM table's foreign key. The tested
        # reader and every persisted legacy event column are unmodified.
        await connection.execute(text("CREATE TABLE conversations (id VARCHAR PRIMARY KEY)"))
        await connection.execute(
            text("INSERT INTO conversations VALUES ('fixture'), ('foreign'), ('unsupported')")
        )
        await connection.run_sync(AgentExecutionEvent.__table__.create)
        rows = [
            {
                "id": event["event_id"],
                "conversation_id": "fixture",
                "message_id": "message-1",
                "event_type": event["python_type"],
                "event_data": event["python_data"],
                "event_time_us": event["event_time_us"],
                "event_counter": event["event_counter"],
            }
            for event in fixture["events"]
        ]
        rows.extend(
            [
                {
                    "id": "audit-only",
                    "conversation_id": "fixture",
                    "message_id": None,
                    "event_type": "status",
                    "event_data": {"status": "running"},
                    "event_time_us": 1000,
                    "event_counter": 6,
                },
                {
                    "id": "foreign-only",
                    "conversation_id": "foreign",
                    "message_id": None,
                    "event_type": "assistant_message",
                    "event_data": {"content": "not part of fixture"},
                    "event_time_us": 1000,
                    "event_counter": 5,
                },
                {
                    "id": "unsupported",
                    "conversation_id": "unsupported",
                    "message_id": None,
                    "event_type": "user_message",
                    "event_data": {"content": [{"type": "image_url", "image_url": {"url": "x"}}]},
                    "event_time_us": 1000,
                    "event_counter": 0,
                },
            ]
        )
        await connection.execute(insert(AgentExecutionEvent), rows)

    store = SqlSessionEventLogStoreV2()
    service = SessionEventLogServiceV2(strategy="ordered-sql-event-log", store=store)
    with pytest.raises(RuntimeV2Error, match="text content only"):
        await capture_legacy_session_archive(store, authorized_conversation_id="unsupported")
    archive = await capture_legacy_session_archive(store, authorized_conversation_id="fixture")
    expected = await service.materialize_model_messages(conversation_id="fixture", page_size=2)
    assert expected == fixture["expected_messages"]
    await engine.dispose()
    print(json.dumps({"archive": archive, "expected": expected}))


if __name__ == "__main__":
    url = os.environ["DATABASE_URL"]
    with TemporaryDirectory(prefix="agistack-legacy-replay-") as directory:
        dotenv = Path(directory) / ".env"
        dotenv.write_text(f"DATABASE_URL={url}\n", encoding="utf-8")
        with patch.dict(Settings.model_config, {"env_file": dotenv}):
            asyncio.run(verify_fixture())
