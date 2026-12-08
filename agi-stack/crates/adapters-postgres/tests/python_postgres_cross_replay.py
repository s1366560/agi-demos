"""Run by postgres_cross_replay.rs against the same disposable database."""

import asyncio
import json
import os

import asyncpg
import pytest

from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.plugins.v2.session_surface_postgres import (
    AuthorizedSurfaceScope,
    read_postgres_surface_membership,
)


async def main() -> None:
    connection = await asyncpg.connect(os.environ["AGISTACK_SESSION_SURFACE_TEST_DSN"])
    scope = AuthorizedSurfaceScope("t", "p", "a")
    try:
        assert await connection.fetchval("SELECT current_database()") == (
            "agistack_cross_replay_fixture"
        )
        async with connection.transaction(readonly=True):
            replay = await read_postgres_surface_membership(
                connection, scope=scope, session_id="same-session"
            )
            for other in [
                AuthorizedSurfaceScope("b", "p", "a"),
                AuthorizedSurfaceScope("t", "b", "a"),
                AuthorizedSurfaceScope("t", "p", "b"),
            ]:
                independent = await read_postgres_surface_membership(
                    connection, scope=other, session_id="same-session"
                )
                assert len(independent.active) == len(independent.transcript) == 1
            absent = await read_postgres_surface_membership(
                connection, scope=scope, session_id="not-present"
            )
            assert absent.active == absent.transcript == absent.journal == ()
            for session_id, reason in [
                ("corrupt-head", "persisted head"),
                ("unknown-required", "unknown required event"),
                ("oversized", "offline replay byte limit"),
            ]:
                with pytest.raises(RuntimeV2Error, match=reason):
                    await read_postgres_surface_membership(
                        connection, scope=scope, session_id=session_id
                    )
    finally:
        await connection.close()
    print(
        json.dumps(
            {
                "active": [event["seq"] for event in replay.active],
                "transcript": replay.transcript,
                "result_call_id": replay.transcript[2]["payload"]["data"]["call_id"],
                "assistant_tool_calls": replay.transcript[1]["payload"]["data"]["tool_calls"],
                "summary_content": replay.active[1]["payload"]["data"]["content"],
                "future": replay.journal[-1],
            }
        )
    )


if __name__ == "__main__":
    asyncio.run(main())
