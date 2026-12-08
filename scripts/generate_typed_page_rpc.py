#!/usr/bin/env python3
"""Generate strongly typed signed-page RPC client from package contributions.json (P3-2).

Reads declared commands and JSON Schemas from
``plugins/business/agent/contributions.json`` and emits
``plugins/business/agent/ui/signed/generatedAgentRpc.ts``.

Supports ``--check`` for CI drift enforcement so command renames or schema
changes immediately break TypeScript compilation and CI parity checks.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import sys
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_CONTRIBUTIONS = REPO_ROOT / "plugins/business/agent/contributions.json"
DEFAULT_OUTPUT = REPO_ROOT / "plugins/business/agent/ui/signed/generatedAgentRpc.ts"


def _camel_case(command_id: str) -> str:
    parts = [p for p in command_id.replace("_", "-").split("-") if p]
    if not parts:
        raise ValueError(f"Empty command id: {command_id!r}")
    return parts[0] + "".join(p[:1].upper() + p[1:] for p in parts[1:])


_PRIMITIVE_TS_TYPES: dict[str, str] = {
    "string": "string",
    "integer": "number",
    "number": "number",
    "boolean": "boolean",
    "null": "null",
}


def _ts_object_type(schema: dict[str, Any]) -> str:
    props = schema.get("properties")
    if not isinstance(props, dict) or not props:
        return "Record<string, unknown>"
    required = set(schema.get("required") or [])
    fields: list[str] = []
    for key, prop_schema in props.items():
        opt = "" if key in required else "?"
        prop_ts = (
            _ts_type_from_schema(prop_schema) if isinstance(prop_schema, dict) else "unknown"
        )
        fields.append(f"readonly {json.dumps(key)}{opt}: {prop_ts}")
    if schema.get("additionalProperties", True) is not False:
        fields.append("readonly [key: string]: unknown")
    return "{ " + "; ".join(fields) + " }"


def _ts_type_from_schema(schema: dict[str, Any]) -> str:
    if "enum" in schema and isinstance(schema["enum"], list) and schema["enum"]:
        return " | ".join(json.dumps(v) for v in schema["enum"])
    raw_type = schema.get("type")
    if isinstance(raw_type, list):
        return " | ".join(_ts_type_from_schema({**schema, "type": t}) for t in raw_type)
    if isinstance(raw_type, str) and raw_type in _PRIMITIVE_TS_TYPES:
        return _PRIMITIVE_TS_TYPES[raw_type]
    if raw_type == "array":
        items = schema.get("items")
        inner = _ts_type_from_schema(items) if isinstance(items, dict) else "unknown"
        return f"readonly ({inner})[]"
    if raw_type == "object":
        return _ts_object_type(schema)
    return "unknown"


def render_typed_agent_rpc(contributions_path: Path = DEFAULT_CONTRIBUTIONS) -> str:
    raw = json.loads(contributions_path.read_text(encoding="utf-8"))
    commands = raw.get("commands")
    if not isinstance(commands, list) or not commands:
        raise ValueError(f"No commands found in {contributions_path}")

    canonical = json.dumps(commands, sort_keys=True, separators=(",", ":")).encode("utf-8")
    digest = hashlib.sha256(canonical).hexdigest()

    lines: list[str] = [
        "// Generated from plugins/business/agent/contributions.json.",
        f"// Commands SHA-256: {digest}",
        "// Do not edit by hand; run: python3 scripts/generate_typed_page_rpc.py",
        "",
        "import type {",
        "  RichPageCallOptions,",
        "  RichPageRuntime,",
        "} from '../../../../../sdk/memstack-plugin-sdk/src/pageRuntime';",
        "",
        "export const AGENT_RPC_COMMANDS = {",
    ]

    entries: list[tuple[str, str, str]] = []
    for cmd in commands:
        cmd_id = str(cmd["id"])
        method = _camel_case(cmd_id)
        input_schema = cmd.get("input_schema") if isinstance(cmd.get("input_schema"), dict) else {}
        input_ts = _ts_type_from_schema(input_schema)
        entries.append((method, cmd_id, input_ts))
        lines.append(f"  {method}: {json.dumps(cmd_id)},")

    lines.extend(
        [
            "} as const;",
            "",
            "export type AgentRpcCommandId =",
            "  (typeof AGENT_RPC_COMMANDS)[keyof typeof AGENT_RPC_COMMANDS];",
            "",
            "export interface AgentRpcCommandInputMap {",
        ]
    )
    for _, cmd_id, input_ts in entries:
        lines.append(f"  readonly {json.dumps(cmd_id)}: {input_ts};")
    lines.extend(
        [
            "}",
            "",
            "export function invokeAgentRpc<",
            "  K extends AgentRpcCommandId,",
            "  TResult = Record<string, unknown>,",
            ">(",
            "  command: K,",
            "  payload: AgentRpcCommandInputMap[K],",
            "  options?: RichPageCallOptions,",
            "  sdk: Pick<RichPageRuntime, 'invoke'> = window.memstack",
            "): Promise<TResult> {",
            "  return sdk.invoke(",
            "    command,",
            "    payload as Record<string, unknown>,",
            "    options",
            "  ) as Promise<TResult>;",
            "}",
            "",
            "export function createTypedAgentRpc(",
            "  sdk?: Pick<RichPageRuntime, 'invoke'>",
            ") {",
            "  const call = <K extends AgentRpcCommandId, TResult = Record<string, unknown>>(",
            "    command: K,",
            "    payload: AgentRpcCommandInputMap[K],",
            "    options?: RichPageCallOptions",
            "  ): Promise<TResult> => invokeAgentRpc<K, TResult>(command, payload, options, sdk ?? window.memstack);",
            "  return {",
            "    invoke: call,",
        ]
    )

    for method, cmd_id, _ in entries:
        lines.append(
            f"    {method}: <TResult = Record<string, unknown>>("
            f"payload: AgentRpcCommandInputMap[{json.dumps(cmd_id)}], "
            f"options?: RichPageCallOptions"
            f"): Promise<TResult> => call({json.dumps(cmd_id)}, payload, options),"
        )

    lines.extend(
        [
            "  } as const;",
            "}",
            "",
            "export type TypedAgentRpcClient = ReturnType<typeof createTypedAgentRpc>;",
            "",
        ]
    )
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Generate typed signed-page RPC client")
    parser.add_argument("--contributions", type=Path, default=DEFAULT_CONTRIBUTIONS)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args(argv)

    rendered = render_typed_agent_rpc(args.contributions)
    if args.check:
        if not args.output.exists():
            print(f"Typed RPC client missing: {args.output}")
            return 1
        current = args.output.read_text(encoding="utf-8")
        if current != rendered:
            print(
                f"Typed RPC client drift detected in {args.output}. "
                "Run: python3 scripts/generate_typed_page_rpc.py"
            )
            return 1
        print(f"Typed RPC client check passed ({args.output.relative_to(REPO_ROOT)}).")
        return 0

    args.output.write_text(rendered, encoding="utf-8")
    print(f"Generated typed RPC client at {args.output.relative_to(REPO_ROOT)}.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
