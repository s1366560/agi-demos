#!/usr/bin/env python3
"""Generate TypeScript type definitions from Python event types.

This script generates TypeScript type definitions for AgentEventType
to ensure Python and TypeScript are always in sync.

Usage:
    python scripts/generate_event_types.py
    # or via make
    make generate-event-types
"""

import argparse
import importlib.util
import re
import sys
from pathlib import Path

# Load `src/domain/events/types.py` directly without triggering package __init__
# (which imports pydantic), so this gate works under plain stdlib python3.
project_root = Path(__file__).parent.parent
_types_spec = importlib.util.spec_from_file_location(
    "_memstack_event_types",
    project_root / "src" / "domain" / "events" / "types.py",
)
assert _types_spec is not None and _types_spec.loader is not None
_types_mod = importlib.util.module_from_spec(_types_spec)
_types_spec.loader.exec_module(_types_mod)

DELTA_EVENT_TYPES = _types_mod.DELTA_EVENT_TYPES
HITL_EVENT_TYPES = _types_mod.HITL_EVENT_TYPES
INTERNAL_EVENT_TYPES = _types_mod.INTERNAL_EVENT_TYPES
TERMINAL_EVENT_TYPES = _types_mod.TERMINAL_EVENT_TYPES
AgentEventType = _types_mod.AgentEventType
EventCategory = _types_mod.EventCategory
get_event_category = _types_mod.get_event_category
get_frontend_event_types = _types_mod.get_frontend_event_types


def generate_typescript_event_types() -> str:
    """Generate TypeScript type definitions for event types.

    Returns:
        TypeScript code as a string
    """
    lines = [
        "/**",
        " * Auto-generated event types from Python.",
        " *",
        " * DO NOT EDIT MANUALLY - run `make generate-event-types` to regenerate.",
        " */",
        "",
        "// Event Categories",
        "export type EventCategory =",
    ]

    # Generate EventCategory
    categories = [f'  | "{cat.value}"' for cat in EventCategory]
    lines.extend(categories)
    lines.append("  ;")
    lines.append("")

    # Generate AgentEventType
    lines.append("// All Agent Event Types")
    lines.append("export type AgentEventType =")

    frontend_types = get_frontend_event_types()
    for i, event_type in enumerate(frontend_types):
        suffix = ";" if i == len(frontend_types) - 1 else ""
        lines.append(f'  | "{event_type}"{suffix}')

    lines.append("")

    # Generate event type sets (sorted for deterministic output across PYTHONHASHSEED)
    lines.append("// Delta events (not persisted)")
    delta_types = [f'"{v}"' for v in sorted(et.value for et in DELTA_EVENT_TYPES)]
    lines.append(f"export const DELTA_EVENT_TYPES: AgentEventType[] = [{', '.join(delta_types)}];")
    lines.append("")

    lines.append("// Terminal events (stream completion)")
    terminal_types = [f'"{v}"' for v in sorted(et.value for et in TERMINAL_EVENT_TYPES)]
    lines.append(f"export const TERMINAL_EVENT_TYPES: AgentEventType[] = [{', '.join(terminal_types)}];")
    lines.append("")

    lines.append("// HITL events (require user response)")
    hitl_types = [f'"{v}"' for v in sorted(et.value for et in HITL_EVENT_TYPES)]
    lines.append(f"export const HITL_EVENT_TYPES: AgentEventType[] = [{', '.join(hitl_types)}];")
    lines.append("")

    # Generate helper functions
    lines.append("// Helper functions")
    lines.append("export function isTerminalEvent(eventType: AgentEventType): boolean {")
    lines.append("  return TERMINAL_EVENT_TYPES.includes(eventType);")
    lines.append("}")
    lines.append("")

    lines.append("export function isDeltaEvent(eventType: AgentEventType): boolean {")
    lines.append("  return DELTA_EVENT_TYPES.includes(eventType);")
    lines.append("}")
    lines.append("")

    lines.append("export function isHITLEvent(eventType: AgentEventType): boolean {")
    lines.append("  return HITL_EVENT_TYPES.includes(eventType);")
    lines.append("}")
    lines.append("")

    # Generate event type to category mapping
    lines.append("// Event type to category mapping")
    lines.append("export const EVENT_CATEGORIES: Record<AgentEventType, EventCategory> = {")
    for event_type in AgentEventType:
        if event_type not in INTERNAL_EVENT_TYPES:
            category = get_event_category(event_type)
            lines.append(f'  "{event_type.value}": "{category.value}",')
    lines.append("};")
    lines.append("")

    lines.append("export function getEventCategory(eventType: AgentEventType): EventCategory {")
    lines.append('  return EVENT_CATEGORIES[eventType] || "agent";')
    lines.append("}")
    lines.append("")

    # Generate all event types array for iteration
    lines.append("// All event types (for iteration)")
    lines.append("export const ALL_EVENT_TYPES: AgentEventType[] = [")
    for event_type in frontend_types:
        lines.append(f'  "{event_type}",')
    lines.append("];")
    lines.append("")

    return "\n".join(lines)


def check_rust_event_parity() -> list[str]:
    """Verify Rust `AgentEventType` wire tags match Python SSOT 1:1."""
    rust_kind_path = (
        project_root / "agi-stack" / "crates" / "core" / "src" / "agent" / "events" / "kind.rs"
    )
    if not rust_kind_path.is_file():
        return [f"Missing Rust event taxonomy file: {rust_kind_path}"]
    rust_tags = set(re.findall(r'#\[serde\(rename = "([^"]+)"\)\]', rust_kind_path.read_text("utf-8")))
    py_tags = {et.value for et in AgentEventType}
    errors: list[str] = []
    missing_in_rust = sorted(py_tags - rust_tags)
    extra_in_rust = sorted(rust_tags - py_tags)
    if missing_in_rust:
        errors.append(f"Rust AgentEventType missing Python events: {missing_in_rust}")
    if extra_in_rust:
        errors.append(f"Rust AgentEventType has extra undeclared events: {extra_in_rust}")
    return errors


def main() -> int:
    """Generate or verify TypeScript & Rust event types against Python SSOT."""
    parser = argparse.ArgumentParser(description="Generate or verify event type parity.")
    parser.add_argument(
        "--check",
        action="store_true",
        help="Fail without writing if generated TS or Rust event types drifted from Python.",
    )
    args = parser.parse_args()

    output_path = project_root / "web" / "src" / "types" / "generated" / "eventTypes.ts"
    content = generate_typescript_event_types()

    if args.check:
        errors: list[str] = []
        if not output_path.is_file():
            errors.append(f"Missing generated file: {output_path}")
        else:
            existing = output_path.read_text(encoding="utf-8")
            if existing != content:
                errors.append(
                    f"Drift detected in {output_path.relative_to(project_root)} "
                    "(run `uv run python scripts/generate_event_types.py`)"
                )
        errors.extend(check_rust_event_parity())
        if errors:
            print("Event type parity check failed:", file=sys.stderr)
            for item in errors:
                print(f"  - {item}", file=sys.stderr)
            return 1
        print(
            f"Event type parity check passed "
            f"(Python={len(AgentEventType)}, Rust={len(AgentEventType)}, TS={len(get_frontend_event_types())})."
        )
        return 0

    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(content, encoding="utf-8")
    print(f"Generated TypeScript event types at: {output_path} ({len(get_frontend_event_types())} events)")
    rust_errors = check_rust_event_parity()
    if rust_errors:
        for item in rust_errors:
            print(f"WARNING: {item}", file=sys.stderr)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
