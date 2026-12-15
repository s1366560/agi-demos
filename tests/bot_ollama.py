"""Opt-in local model probe, separate from scripted CI. No downloads or cloud credentials."""
import argparse
import json
from pathlib import Path
import tempfile
import time

from bot_http import desktop_host


REQUESTS = (
    "What is 23 + 19?",
    "Compute the registration rate for 84 registrations out of 600 visits as a percentage.",
    "上周有600次访问、84次注册，转化率是多少？",
)


def probe(client, model):
    client.api("plugins/agistack.agent-runtime/toggle", {"enabled": False, "cascade": True})
    assert "agent:default" not in client.api("capabilities")["targets"]
    configured = client.api("p/agistack.llm-router/configure", {
        "provider_id": "openai_compatible", "model": model,
        "activate": True, "base_url": "http://127.0.0.1:11434/v1",
    })
    assert configured["ok"]
    bot = client.api("bots", {
        "name": "Analyst", "role": "Analyst", "description": "Verify conversion rates",
    })
    client.bot = "bot:" + bot["id"]
    for question in REQUESTS:
        start = time.monotonic()
        root = client.send(question)
        while time.monotonic() - start < 60:
            job = next(j for j in client.api("snapshot")["tasks"] if j["task_id"] == root)
            if job["state"] in ("completed", "failed", "waiting_input", "unknown"):
                # Keep the model's output visible for assessment. A well-formed
                # answer alone does not establish that the calculation was right.
                print(json.dumps({
                    "state": job["state"], "seconds": round(time.monotonic() - start, 2),
                    "tokens": job["tokens"], "reply": job["result"][:400],
                }, ensure_ascii=False), flush=True)
                break
            time.sleep(0.2)
        else:
            client.api("control", {"task_id": root, "action": "cancel"})
            print("Timed out after 60 seconds", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", default="qwen2.5:1.5b")
    parser.add_argument("--host", type=Path, default=Path("target/debug/agistack-host"))
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix="bot-local-model-") as folder:
        with desktop_host(args.host.resolve(), Path(folder)) as session:
            probe(session, args.model)
