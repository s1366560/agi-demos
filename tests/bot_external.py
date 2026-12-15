"""Opt-in, networked Bot acceptance using a disposable Host.

The collaboration scenario uses the existing DeepSeek account and, with
--cursor, one locally authenticated Cursor ACP endpoint. This can incur usage.
The HTTPS-only scenario passes no model credentials to its temporary Host.
"""
import argparse
import hashlib
import ipaddress
import os
from pathlib import Path
import re
import shutil
import socket
import tempfile
import time
import unicodedata
import urllib.error

from bot_http import desktop_host

PROVIDER = {"provider": "deepseek", "model": "deepseek-flash"}
ROOT = "p/agistack.bot/"
DOMAIN = "example.com"
FILTER = "AGISTACK_BOT_REFERENCE_FAKE_DNS_HOSTS"


def verify_network(host):
    addresses = {ipaddress.ip_address(a[4][0]) for a in socket.getaddrinfo(DOMAIN, 443)}
    synthetic = ipaddress.ip_network("198.18.0.0/15")
    fake = bool(addresses) and all(a in synthetic for a in addresses)
    for allow in ("", DOMAIN):
        with tempfile.TemporaryDirectory(prefix="bot-https-") as folder, desktop_host(
            host, Path(folder), provider_env={FILTER: allow}, acp_targets=[]
        ) as client:
            bot = client.api("bots", {"name": "Reference check", "allow_public_links": True})
            channel = "bot:" + bot["id"]

            def save(fields, *, denied=False):
                try:
                    response = client.api(ROOT + "materials/save",
                                          {"conversation_id": channel, **fields})
                except urllib.error.HTTPError as exc:
                    if not denied or exc.code not in (400, 403):
                        raise
                    return None
                assert not denied, "a restricted destination was accepted"
                return response

            link = {"kind": "link", "source": "https://example.com/"}
            save({"kind": "link", "source": "https://127.0.0.1/"}, denied=True)
            first = save(link, denied=fake and not allow)
            if first is None:
                print("Strict guard rejected a proxy address")
                continue
            assert first["digest"] == hashlib.sha256(first["content"].encode()).hexdigest()
            assert first["version"] == 1 and first["content"]
            second = save({"refresh_id": first["id"]})
            assert second["version"] == 2 and second["id"] == first["id"]
            old = client.api(f'material?conversation_id={channel}&id={first["id"]}&version=1')
            assert first == old
            client.api("bots", {**bot, "allow_public_links": False})
            save({"refresh_id": first["id"]}, denied=True)
            print("HTTPS verification passed", {"synthetic_dns": fake, "allow": bool(allow),
                  "bytes": len(first["content"].encode()), "versions": [1, 2]})


def check_calculation(text, *, require_inline=False):
    plain = unicodedata.normalize("NFKC", text)
    if require_inline:
        # An operand in a later subtraction must not mask a wrong rate.
        formulas = re.findall(r"\\\((.*?)\\\)(\s*(?:个百分点|\\?%))?", plain)
        plain = ";".join(re.split(r"=|\\approx|≈", expr)[-1] + unit for expr, unit in formulas)
    else:
        # A labeled field already supplies the unit. Only normalize a whole
        # numeric field, never a percent, expression or partial value.
        plain = re.sub(r"(^|[;\n。])[ \t]*增加百分点:[ \t]*(\d+(?:\.\d+)?)[ \t]*(?=[;\n。]|$)",
                       r"\g<1>\g<2>个百分点", plain)
    plain = re.sub(r"[\s*]|\\[!,;:]", "", plain).replace(r"\%", "%")
    plain = plain.replace(r"\text{个百分点}", "个百分点")
    plain = re.sub(r"(?:\\[)\]]|\${1,2})(?=个百分点|%)", "", plain)
    for number in [r"(?<![\d.])14(?:\.0+)?%", r"(?<![\d.])16(?:\.0+)?%",
                   r"(?<![\d.])2(?:\.0+)?个百分点", r"(?<![\d.])14\.29%"]:
        assert re.search(number, plain), "Expected numerical result missing: " + number


def verify_team(client, cursor, recovery_db=None):
    client.api("plugins/agistack.agent-runtime/toggle", {"enabled": False, "cascade": True})
    caps = client.api("capabilities")
    assert "agent:default" not in caps["targets"]
    assert any(all(m[k] == v for k, v in PROVIDER.items()) for m in caps["models"])
    before = client.api("p/agistack.llm-router/catalog?configured_only=true")
    assert before["active_provider"] == "local"
    if cursor:
        assert "acp:cursor" in caps["targets"]
    reviewer = client.api("bots", {
        **PROVIDER, "name": "独立复核", "instructions": "只使用题中数字独立计算，用中文回答。"
    })
    lead = client.api("bots", {
        **PROVIDER, "name": "主持", "targets": ["acp:cursor"] if cursor else [],
        "instructions": "按要求分工。每个目标只委派一次，不重发，不得声称未验证的结果。"
    })
    room = client.api("rooms", {"name": "虚构数据复核", "host_id": lead["id"],
                                "members": [lead["id"], reviewer["id"]]})
    client.bot = "room:" + room["id"]
    targets = {"bot:" + reviewer["id"]}
    if cursor:
        targets.add("acp:cursor")
    peers = "@独立复核 和 acp:cursor" if cursor else "@独立复核"
    question = (
        f"请实际并行委派给 {peers}，让每位各自独立核算一次。只发给他们以下虚构数字与计算要求，"
        "不用工具、禁止访问任何文件。上周访问600注册84，本周访问800注册128。"
        "每位用中文写出两周注册率、增加几个百分点及注册率的相对增长百分比，百分数保留两位小数。"
        "收齐后核对并简明汇总全部四个数字，区分实际结果与未完成项。失败不得重试。"
    )
    if cursor:
        question += (
            r"主持最终请用中文逐项列出四个数值，每项使用独立的行内 LaTeX 公式 \(…\) 写出算式和数值结果。"
            r"使用 \frac 排版分数。百分号写成 \%。百分点差这一项用两周注册率的小数之差乘以 100，"
            "结果只写数字，不带百分号，在公式外紧跟中文单位“个百分点”。"
        )
    if recovery_db:
        from bot_team_recovery import lose_ack, resume_events, verify_recovery
        question += (
            "先在聊天中向我公开说明计划，首轮用一次 delegate 的 assignments 同时发给两位。"
            "第一位结果返回、另一位尚未返回时，请主动发一次阶段汇报，说明已收到什么、还在等谁，无需我追问。"
            "两份复核都是必需项。待两份有效结果都到后再独立验算，在最终答复中明确列出两位的复核结论及简短公式。"
        )
    start = time.monotonic()
    body = {"message_id": "conversion", "conversation_id": client.bot,
            "text": question, "mentions": [reviewer["id"]]}
    catch_up = None
    if recovery_db:
        client, receipt = lose_ack(client, body)
    else:
        receipt = client.api("messages", body, 202)
        assert client.api("messages", body, 202) == receipt
    root = receipt["task_id"]
    seen = set()
    while time.monotonic() - start < 140:
        snap = client.api("snapshot")
        tasks = {j["task_id"]: j for j in snap["tasks"] if j["root_task_id"] == root}
        for event in snap["messages"]:
            if event["seq"] in seen or event["root_task_id"] != root:
                continue
            seen.add(event["seq"])
            executor = tasks[event["task_id"]]["target"]
            label = "Cursor" if executor == "acp:cursor" else (
                    "Coordinator" if event["task_id"] == root else "Reviewer")
            if event["type"] != "task.progress" or event["visible"]:
                print(round(time.monotonic() - start, 2), event["type"], label, flush=True)
        if tasks[root]["state"] in ("completed", "failed", "unknown", "cancelled",
                                     "waiting_input", "waiting_approval"):
            break
        # Allow the host to review a failed peer. An unknown effect cannot be replayed.
        stop_states = ("unknown",) if recovery_db else ("failed", "unknown")
        if any(t["target"] == "acp:cursor" and t["state"] in stop_states for t in tasks.values()) and (
            not recovery_db or all(t["state"] in ("completed", "unknown", "failed", "cancelled")
                                   for key, t in tasks.items() if key != root)
        ):
            break
        if recovery_db and catch_up is None and len(tasks) >= 3:
            client, catch_up = resume_events(client, body, root, snap["revision"])
        time.sleep(0.2)
    after = client.api("p/agistack.llm-router/catalog?configured_only=true")
    assert (before["active_provider"], before["active_model"]) == (
        after["active_provider"], after["active_model"])
    issues = verify_recovery(client, recovery_db, body, receipt, snap, catch_up) if recovery_db else []
    verify_results(client, root, tasks, targets, cursor, issues)


def verify_results(client, root, tasks, targets, cursor, issues):
    if cursor:
        cursor_task = next((t for t in tasks.values() if t["target"] == "acp:cursor"), None)
        if cursor_task and cursor_task["state"] == "unknown":
            raise AssertionError("Cursor returned no verifiable result. Outcome unknown. Global binding unchanged.")
        if cursor_task and cursor_task["state"] == "failed":
            reason = "Cursor plan unavailable" if "Cursor plan" in cursor_task["result"] else "Cursor failed"
            if "requires a payment method" in cursor_task["result"]:
                reason = "Cursor requires a payment method"
            raise AssertionError(reason + ". Global binding unchanged.")
    assert tasks[root]["state"] == "completed", tasks[root]["state"]
    children = [t for t in tasks.values() if t["task_id"] != root]
    assert len(children) == len(targets) and {t["target"] for t in children} == targets
    for task in [*children, tasks[root]]:
        assert task["state"] == "completed"
        role = "host" if task["task_id"] == root else (
            "Cursor" if task["target"] == "acp:cursor" else "reviewer")
        try:
            check_calculation(task["result"], require_inline=cursor and role == "host")
            print(role, "verified all four values")
        except AssertionError:
            layout = " in inline LaTeX" if cursor and role == "host" else ""
            issues.append(f"{role} reported completed without the four required values{layout}")
        exchange = client.api("exchange?task_id=" + task["task_id"])
        kinds = [event["type"] for event in exchange]
        assert kinds.count("task.result") == 1
        if task["task_id"] != root:
            assert kinds.count("task.delegate") == 1
            assert kinds.count("task.accepted") == 1
            assert kinds.index("task.delegate") < kinds.index("task.accepted") < kinds.index("task.result")
    assert len(client.api("deliveries?conversation_id=" + client.bot)) == 1
    if issues:
        raise AssertionError(" | ".join(issues))
    print("Verified each result: 14%, 16%, +2 pp, +14.29%. Global binding unchanged.")


def main():
    if not __debug__:
        raise SystemExit("Run live checks with Python assertions enabled.")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--host", type=Path, default=Path("target/debug/agistack-host"))
    parser.add_argument("--https", action="store_true")
    parser.add_argument("--deepseek", action="store_true")
    parser.add_argument("--cursor", action="store_true", help="Use a signed-in cursor-agent with --deepseek")
    parser.add_argument("--recovery", action="store_true", help="Lose the initial reply and reconnect during real collaboration")
    args = parser.parse_args()
    if args.recovery and not args.cursor:
        parser.error("--recovery requires --deepseek --cursor")
    if not (args.https or args.deepseek) or args.cursor and not args.deepseek:
        parser.error("select --https or --deepseek [--cursor]")
    if args.https:
        verify_network(args.host.resolve())
    if args.deepseek:
        if not os.environ.get("DEEPSEEK_API_KEY"):
            parser.error("DEEPSEEK_API_KEY must be configured in the host environment")
        with tempfile.TemporaryDirectory(prefix="bot-team-") as folder:
            env = {"LLM_PROVIDER": "local", "LLM_MODEL": "echo",
                   "DEEPSEEK_API_KEY": os.environ["DEEPSEEK_API_KEY"]}
            if os.environ.get("AGISTACK_LLM_FAKE_DNS_HOST") == "api.deepseek.com":
                env["AGISTACK_LLM_FAKE_DNS_HOST"] = "api.deepseek.com"
            targets = []
            cwd = Path(folder) / "empty"
            cwd.mkdir()
            if args.cursor:
                command = shutil.which("cursor-agent")
                if not command:
                    parser.error("cursor-agent is not installed")
                targets.append({"name": "cursor", "command": command,
                                "args": ["--mode", "ask", "--sandbox", "enabled", "acp"],
                                "cwd": str(cwd), "home": str(Path.home()),
                                "tenant_id": "default", "user_id": "local-owner"})
            with desktop_host(args.host.resolve(), Path(folder), provider_env=env,
                              acp_targets=targets) as client:
                try:
                    db = Path(folder) / "data" / "agistack.db" if args.recovery else None
                    verify_team(client, args.cursor, db)
                finally:
                    assert not list(cwd.iterdir())


if __name__ == "__main__":
    main()
