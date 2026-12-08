#!/usr/bin/env python3
"""AST-based cross-boundary import ratchet between `src/` and `plugins/` (P3-1).

Enforces strict monotonic convergence toward zero direct cross-boundary Python
imports:
- `src/` production modules must not add imports from `plugins.*`
- `plugins/` production modules must not add imports from `src.*`

Existing legacy couplings are recorded in
`scripts/cross-boundary-import-baseline.json` as per-file integer ceilings.
`--strict-baseline` also rejects stale (deleted) or over-generous entries.
"""

from __future__ import annotations

import argparse
import ast
import json
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[1]
DEFAULT_BASELINE_REL_PATH = Path("scripts/cross-boundary-import-baseline.json")
SKIP_DIR_NAMES = frozenset({"__pycache__", "node_modules", ".venv", ".git", "tests", "dist"})


def _is_skipped(rel_parts: tuple[str, ...]) -> bool:
    for part in rel_parts:
        if part in SKIP_DIR_NAMES:
            return True
    name = rel_parts[-1] if rel_parts else ""
    return name.startswith("test_") or name.endswith("_test.py")


def count_forbidden_imports(py_file: Path, forbidden_prefix: str) -> int:
    """Count AST import statements targeting `forbidden_prefix` (or submodules)."""
    try:
        tree = ast.parse(py_file.read_text(encoding="utf-8"), filename=str(py_file))
    except (SyntaxError, UnicodeDecodeError):
        return 0

    count = 0
    prefix_dot = f"{forbidden_prefix}."
    for node in ast.walk(tree):
        if isinstance(node, ast.Import):
            for alias in node.names:
                if alias.name == forbidden_prefix or alias.name.startswith(prefix_dot):
                    count += 1
        elif isinstance(node, ast.ImportFrom):
            mod = node.module or ""
            if node.level == 0 and (mod == forbidden_prefix or mod.startswith(prefix_dot)):
                count += 1
    return count


def scan_cross_boundary_imports(root: Path) -> dict[str, int]:
    """Return `{rel_posix_path: forbidden_import_count}` for all non-zero files."""
    counts: dict[str, int] = {}
    scans = (
        (root / "src", "plugins"),
        (root / "plugins", "src"),
    )
    for base_dir, forbidden_prefix in scans:
        if not base_dir.exists():
            continue
        for py_file in sorted(base_dir.rglob("*.py")):
            rel = py_file.relative_to(root)
            if _is_skipped(rel.parts):
                continue
            found = count_forbidden_imports(py_file, forbidden_prefix)
            if found > 0:
                counts[rel.as_posix()] = found
    return dict(sorted(counts.items()))


def load_baseline(path: Path) -> dict[str, int]:
    if not path.exists():
        return {}
    raw = json.loads(path.read_text(encoding="utf-8"))
    files = raw.get("files", raw) if isinstance(raw, dict) else {}
    return {str(k): int(v) for k, v in files.items()}


def write_baseline(path: Path, counts: dict[str, int]) -> None:
    src_to_plugins = sum(v for k, v in counts.items() if k.startswith("src/"))
    plugins_to_src = sum(v for k, v in counts.items() if k.startswith("plugins/"))
    payload = {
        "schema_version": 1,
        "summary": {
            "total_files": len(counts),
            "src_to_plugins_imports": src_to_plugins,
            "plugins_to_src_imports": plugins_to_src,
        },
        "files": dict(sorted(counts.items())),
    }
    path.write_text(json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")


def check_ratchet(
    root: Path,
    baseline: dict[str, int],
    *,
    strict_baseline: bool = False,
) -> list[str]:
    actual = scan_cross_boundary_imports(root)
    violations: list[str] = []

    for rel_path, count in actual.items():
        ceiling = baseline.get(rel_path, 0)
        if count > ceiling:
            if ceiling == 0:
                violations.append(
                    f"{rel_path}: introduces {count} cross-boundary import(s) "
                    "(new src<->plugins direct imports are prohibited)"
                )
            else:
                violations.append(
                    f"{rel_path}: {count} cross-boundary import(s) exceeds ratcheted ceiling "
                    f"{ceiling} (net growth is prohibited)"
                )

    if strict_baseline:
        for rel_path, ceiling in sorted(baseline.items()):
            current = actual.get(rel_path, 0)
            if current == 0:
                violations.append(
                    f"{rel_path}: stale baseline entry (file removed or 0 cross-boundary imports; "
                    "run --tighten)"
                )
            elif current < ceiling:
                violations.append(
                    f"{rel_path}: loose baseline ceiling {ceiling} exceeds actual {current} "
                    "(run --tighten)"
                )

    return violations


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="AST cross-boundary import ratchet")
    parser.add_argument("--root", type=Path, default=REPO_ROOT)
    parser.add_argument("--baseline", type=Path, default=None)
    parser.add_argument("--tighten", action="store_true")
    parser.add_argument("--strict-baseline", action="store_true")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    baseline_path = args.baseline or (root / DEFAULT_BASELINE_REL_PATH)

    if args.tighten:
        counts = scan_cross_boundary_imports(root)
        write_baseline(baseline_path, counts)
        src_count = sum(v for k, v in counts.items() if k.startswith("src/"))
        plugin_count = sum(v for k, v in counts.items() if k.startswith("plugins/"))
        print(
            f"Tightened cross-boundary import baseline: {len(counts)} files "
            f"(src->plugins={src_count}, plugins->src={plugin_count})"
        )
        return 0

    baseline = load_baseline(baseline_path)
    violations = check_ratchet(root, baseline, strict_baseline=args.strict_baseline)
    if violations:
        print(f"Cross-boundary import ratchet failed with {len(violations)} violation(s):")
        for item in violations:
            print(f"  - {item}")
        return 1

    src_count = sum(v for k, v in baseline.items() if k.startswith("src/"))
    plugin_count = sum(v for k, v in baseline.items() if k.startswith("plugins/"))
    print(
        f"Cross-boundary import ratchet passed ({len(baseline)} legacy files; "
        f"src->plugins={src_count}, plugins->src={plugin_count})."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
