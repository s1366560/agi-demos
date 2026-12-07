"""Both installed guest readers can serve old hosts and negotiate a scoped v2 call."""

import asyncio
import json
import sys

import pytest

from src.host.operations import guest_transport

pytestmark = pytest.mark.unit


@pytest.mark.parametrize(
    "package", ["workspace", "knowledge", "automation", "environments", "billing", "agent"]
)
@pytest.mark.parametrize("versioned", [False, True], ids=["legacy-host", "v2-host"])
async def test_installed_guest_replies_in_negotiated_format(package, versioned):
    name = "stdio_v2" if versioned else "stdio"
    proc = await asyncio.create_subprocess_exec(
        sys.executable,
        "-m",
        f"plugins.business.{package}.guest.{name}",
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
    )
    try:
        async with asyncio.timeout(15):
            start = {
                "operation": "unregistered",
                "payload": {},
                "user_id": "u",
                "tenant_id": "t",
                "project_id": "p",
            }
            if versioned:
                hello = json.loads(await proc.stdout.readline())
                assert hello["type"] == "hello" and 2 in hello["versions"]
                start.update(
                    type="start", protocol_version=2, request_id="abc", future_extension=True
                )
            proc.stdin.write(json.dumps(start).encode() + b"\n")
            await proc.stdin.drain()
            result = json.loads(await proc.stdout.readline())
            assert result["type"] == "result"
            assert result["code"] == "forbidden"
            assert result.get("request_id") == ("abc" if versioned else None)
            assert await proc.wait() == 0
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()


async def _no_bridge(*_args):
    pytest.fail("unexpected bridge call")


@pytest.fixture
def launch_guest(tmp_path, monkeypatch):
    """Select the installed test reader through the normal command entrypoints."""
    from types import SimpleNamespace

    from src.host.operations.agent_package.runtime import run_agent_command
    from src.host.operations.business_guest.grant import issue_grant
    from src.host.operations.business_guest.runtime import run_business_command

    app = SimpleNamespace(
        user=SimpleNamespace(id="u"), scope=SimpleNamespace(tenant_id="t", project_id="p")
    )
    monkeypatch.setattr("src.host.operations.agent_package.runtime._ROOT", tmp_path)
    monkeypatch.setattr("src.host.operations.business_guest.runtime._ROOT", tmp_path)

    async def run(package, source, *, versioned=True, progress=None):
        operation = "app.agent.list" if package == "agent" else "app.workspace.directory.read"
        module = "stdio_v2.py" if versioned else "stdio.py"
        directory = tmp_path / "plugins" / "business" / package / "guest"
        directory.mkdir(parents=True, exist_ok=True)
        # Ensure this test installation wins over the regular package on sys.path.
        for parent in directory.parents:
            if parent == tmp_path:
                break
            (parent / "__init__.py").touch()
        (directory / "__init__.py").touch()
        (directory / module).write_text(source)
        plugin_id = "memstack-" + package
        grant = issue_grant(
            plugin_id=plugin_id,
            command_id="one",
            release_digest="signed",
            operation=operation,
            approved_permissions=frozenset({operation}),
        )
        if package == "agent":
            return await run_agent_command(app, operation, {}, progress, grant=grant)
        return await run_business_command(app, plugin_id, operation, {}, progress, grant=grant)

    children = []
    spawn = asyncio.create_subprocess_exec

    async def capture(*args, **kwargs):
        child = await spawn(*args, **kwargs)
        children.append(child)
        return child

    monkeypatch.setattr(asyncio, "create_subprocess_exec", capture)
    yield run
    assert len(children) == 1
    assert children[0].returncode is not None


_LEGACY = """
import json, sys
from pathlib import Path
start = json.loads(input())
assert set(start) == {"operation", "user_id", "project_id", "tenant_id", "payload"}
with Path("invocations").open("a") as f:
    f.write("start\\n")
print(json.dumps({"type": "result", "ok": True, "output": {"legacy": True}}), flush=True)
"""

_V2 = """
import json, sys
from pathlib import Path
print(json.dumps({"type": "hello", "versions": [3, 2], "extension": 0}), flush=True)
start = json.loads(input())
assert start["protocol_version"] == 2 and start["type"] == "start" and start["request_id"]
def write(**frame):
    msg = {"request_id": start["request_id"], "protocol_version": 2, "extension": 0, **frame}
    print(json.dumps(msg), flush=True)
"""


@pytest.mark.parametrize("package", ["workspace", "agent"])
async def test_new_host_sends_exact_legacy_start_once(package, launch_guest, tmp_path):
    assert await launch_guest(package, _LEGACY, versioned=False) == {"legacy": True}
    assert (tmp_path / "invocations").read_text().splitlines() == ["start"]


@pytest.mark.parametrize("package", ["workspace", "agent"])
async def test_continuous_progress_expires_and_reaps(package, launch_guest, tmp_path, monkeypatch):
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

    monkeypatch.setattr(guest_transport, "_CALL_SECONDS", 0.6)
    events = asyncio.Queue()
    source = (
        _V2
        + """
from threading import Event, Thread
stop = Event()
def publish():
    while not stop.wait(0.02):
        write(type="progress", data={"alive": True})
thread = Thread(target=publish)
thread.start()
cancel = json.loads(input())
stop.set()
thread.join()
assert cancel["type"] == "cancel" and cancel["request_id"] == start["request_id"]
Path("cancelled").touch()
"""
    )
    async with asyncio.timeout(4):
        with pytest.raises(OptionalBusinessError, match="deadline exceeded"):
            await launch_guest(package, source, progress=events.put)
    assert events.qsize() > 1
    assert (tmp_path / "cancelled").is_file()


@pytest.mark.parametrize("package", ["workspace", "agent"])
@pytest.mark.parametrize("expire", [True, False], ids=["deadline", "caller-cancel"])
async def test_blocked_bridge_unwinds_and_ignoring_guest_is_reaped(
    package, expire, launch_guest, monkeypatch, tmp_path
):
    from src.host.operations.agent_package import runtime as agent
    from src.host.operations.business_guest import runtime as business
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

    entered, released = asyncio.Event(), asyncio.Event()

    async def bridge(_bridge, _message, _progress):
        entered.set()
        try:
            await asyncio.Future()
        finally:
            released.set()

    monkeypatch.setattr(agent if package == "agent" else business, "_serve", bridge)
    monkeypatch.setattr(guest_transport, "_CALL_SECONDS", 0.65 if expire else 10)
    source = (
        _V2
        + """
from threading import Event
write(type="call", id=1, method="read", params={})
cancel = json.loads(input())
assert cancel["type"] == "cancel" and cancel["request_id"] == start["request_id"]
Path("cancelled").touch()
Event().wait()
"""
    )
    async with asyncio.timeout(4):
        call = asyncio.create_task(launch_guest(package, source))
        await entered.wait()
        if expire:
            with pytest.raises(OptionalBusinessError, match="deadline exceeded"):
                await call
        else:
            call.cancel()
            with pytest.raises(asyncio.CancelledError):
                await call
    assert released.is_set() and (tmp_path / "cancelled").is_file()


@pytest.mark.parametrize("package", ["workspace", "agent"])
async def test_stale_bridge_call_is_rejected_before_dispatch(package, launch_guest, monkeypatch):
    from src.host.operations.agent_package import runtime as agent
    from src.host.operations.business_guest import runtime as business
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

    monkeypatch.setattr(agent if package == "agent" else business, "_serve", _no_bridge)
    source = _V2 + 'write(type="call", request_id="other", id=1, method="read", params={})'
    with pytest.raises(OptionalBusinessError, match="mismatched"):
        await launch_guest(package, source)


async def test_no_common_version_never_sends_command_or_retries(launch_guest, tmp_path):
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

    source = """
from pathlib import Path
with Path("launches").open("a") as f:
    f.write("spawn\\n")
print('{"type":"hello","versions":[3]}', flush=True)
if input():
    Path("started").touch()
"""
    with pytest.raises(OptionalBusinessError, match="no supported"):
        await launch_guest("workspace", source)
    assert (tmp_path / "launches").read_text().splitlines() == ["spawn"]
    assert not (tmp_path / "started").exists()


async def test_startup_and_execution_share_one_budget(launch_guest, monkeypatch):
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

    spawn = asyncio.create_subprocess_exec

    async def delayed_spawn(*args, **kwargs):
        await asyncio.sleep(0.35)
        return await spawn(*args, **kwargs)

    monkeypatch.setattr(asyncio, "create_subprocess_exec", delayed_spawn)
    monkeypatch.setattr(guest_transport, "_CALL_SECONDS", 0.6)
    source = (
        _V2
        + """
from threading import Event
Event().wait(0.4)
write(type="result", ok=True, output={})
"""
    )
    with pytest.raises(OptionalBusinessError, match="deadline exceeded"):
        await launch_guest("workspace", source)


@pytest.mark.parametrize(
    "package,operation",
    [("agent", "app.agent.list"), ("workspace", "app.workspace.directory.read")],
)
@pytest.mark.parametrize("cancel", [True, False], ids=["cancel", "stale-reply"])
async def test_installed_reader_cancels_pending_command(package, operation, cancel):
    proc = await asyncio.create_subprocess_exec(
        sys.executable,
        "-m",
        f"plugins.business.{package}.guest.stdio_v2",
        stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
    )

    async def send(frame):
        proc.stdin.write(
            json.dumps({"protocol_version": 2, "request_id": "one", **frame}).encode() + b"\n"
        )
        await proc.stdin.drain()

    try:
        async with asyncio.timeout(10):
            assert json.loads(await proc.stdout.readline())["type"] == "hello"
            await send(
                {
                    "type": "start",
                    "operation": operation,
                    "payload": {},
                    "user_id": "u",
                    "tenant_id": "t",
                    "project_id": "p",
                    "extension": None,
                }
            )
            call = json.loads(await proc.stdout.readline())
            assert call["type"] == "call" and call["request_id"] == "one"
            if cancel:
                await send({"type": "cancel"})
                assert await proc.stdout.readline() == b""
            else:
                await send({"id": call["id"], "request_id": "stale", "ok": True, "output": {}})
                failure = json.loads(await proc.stdout.readline())
                assert failure["ok"] is False and failure["request_id"] == "one"
            assert await proc.wait() == 0
    finally:
        if proc.returncode is None:
            proc.kill()
            await proc.wait()


@pytest.mark.parametrize("package", ["workspace", "agent"])
async def test_corrupt_result_after_side_effect_is_never_replayed(package, launch_guest, tmp_path):
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

    source = (
        _V2
        + """
with Path("writes").open("a") as f:
    f.write("committed\\n")
print("broken json", flush=True)
"""
    )
    with pytest.raises(OptionalBusinessError, match="invalid guest frame"):
        await launch_guest(package, source)
    assert (tmp_path / "writes").read_text().splitlines() == ["committed"]


async def test_failed_business_reader_preserves_bounded_stderr(launch_guest):
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

    source = """
import sys
input()
sys.stderr.write("x" * 100000 + "reader stopped")
"""
    with pytest.raises(OptionalBusinessError, match="reader stopped") as failure:
        await launch_guest("workspace", source, versioned=False)
    assert failure.value.code == "runtime_unavailable"
    assert len(str(failure.value)) <= 2000
