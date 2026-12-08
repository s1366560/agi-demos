#!/usr/bin/env python3
"""Repo-wide source file line-count ratchet gate.

Enforces the repository rule in AGENTS.md ("Small files: 200-400 lines typical,
800 max") across Python, TypeScript/TSX, and Rust production source files:

1. Every new or non-baselined first-party production file must be <= 800 lines.
2. Legacy files above 800 lines are recorded in
   `scripts/file-size-ratchet-baseline.json` and may only stay equal or shrink;
   any net line-count increase fails the gate.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

MAX_FILE_LINES = 800
DEFAULT_BASELINE_REL_PATH = "scripts/file-size-ratchet-baseline.json"

SCAN_ROOTS: tuple[str, ...] = (
    "src",
    "sdk",
    "plugins",
    "web/src",
    "agi-stack/crates",
    "agi-stack/apps",
    "agi-stack/packages",
)

SOURCE_SUFFIXES: frozenset[str] = frozenset({".py", ".rs", ".ts", ".tsx"})

PRUNED_DIR_NAMES: frozenset[str] = frozenset(
    {
        ".git",
        ".mypy_cache",
        ".pnpm",
        ".pytest_cache",
        ".ruff_cache",
        ".venv",
        "__pycache__",
        "__tests__",
        "build",
        "bundled",
        "coverage",
        "dist",
        "dist-compat",
        "dist-project-packages",
        "node_modules",
        "out",
        "out-compat",
        "target",
        "tests",
        "vendor",
        "venv",
    }
)


def is_excluded_source_file(rel_path: Path) -> bool:
    """Return True when *rel_path* is a test, declaration, or generated file."""
    name = rel_path.name
    if name.endswith(".d.ts"):
        return True
    if name.startswith("generated_") or name.startswith("generated.") or name == "generated.rs":
        return True
    if (
        name in {"test.rs", "tests.rs"}
        or name.startswith("test_")
        or name.endswith(("_test.py", "_tests.rs"))
    ):
        return True
    return name.endswith((".test.ts", ".test.tsx", ".spec.ts", ".spec.tsx"))


def count_lines(file_path: Path) -> int:
    """Count LF-delimited lines, including an unterminated final line."""
    data = file_path.read_bytes()
    if not data:
        return 0
    return data.count(b"\n") + (0 if data.endswith(b"\n") else 1)


def iter_production_source_files(
    repo_root: Path,
    scan_roots: tuple[str, ...] = SCAN_ROOTS,
) -> list[Path]:
    """Return sorted repo-relative paths of first-party production source files."""
    collected: list[Path] = []
    for root_rel in scan_roots:
        start = repo_root / root_rel
        if not start.is_dir():
            continue
        stack = [start]
        while stack:
            current = stack.pop()
            for entry in current.iterdir():
                if entry.is_symlink():
                    continue
                if entry.is_dir():
                    if entry.name not in PRUNED_DIR_NAMES:
                        stack.append(entry)
                    continue
                if entry.suffix not in SOURCE_SUFFIXES:
                    continue
                rel = entry.relative_to(repo_root)
                if is_excluded_source_file(rel):
                    continue
                collected.append(rel)
    collected.sort(key=lambda item: item.as_posix())
    return collected


def load_baseline(baseline_path: Path) -> dict[str, int]:
    """Load the per-file line ceiling baseline JSON."""
    return parse_baseline(baseline_path.read_text(encoding="utf-8"), str(baseline_path))


def parse_baseline(document: str, source: str) -> dict[str, int]:
    payload = json.loads(document)
    if not isinstance(payload, dict) or payload.get("max_lines_default") != MAX_FILE_LINES:
        raise ValueError(
            f"Invalid baseline format in {source}: expected default of {MAX_FILE_LINES}"
        )
    files = payload.get("files")
    if not isinstance(files, dict):
        raise ValueError(f"Invalid baseline format in {source}: 'files' must be an object")
    result: dict[str, int] = {}
    for key, value in files.items():
        if not isinstance(key, str) or not isinstance(value, int) or value <= MAX_FILE_LINES:
            raise ValueError(
                f"Invalid baseline entry {key!r}: {value!r} (must be int > {MAX_FILE_LINES})"
            )
        result[key] = value
    return result


def compute_ratchet_baseline(
    repo_root: Path,
    existing_baseline: dict[str, int] | None = None,
    *,
    max_lines: int = MAX_FILE_LINES,
    ratchet_only: bool = False,
) -> dict[str, int]:
    """Compute a sorted baseline map of files exceeding *max_lines*.

    When *ratchet_only* is True and *existing_baseline* is provided, ceilings may
    only decrease or be removed; unbaselined >max_lines files are not added.
    """
    updated: dict[str, int] = {}
    for rel in iter_production_source_files(repo_root):
        key = rel.as_posix()
        lines = count_lines(repo_root / rel)
        if lines <= max_lines:
            continue
        if ratchet_only and existing_baseline is not None:
            if key in existing_baseline:
                updated[key] = min(lines, existing_baseline[key])
        else:
            updated[key] = lines
    return dict(sorted(updated.items()))


def write_baseline(
    baseline_path: Path, baseline: dict[str, int], max_lines: int = MAX_FILE_LINES
) -> None:
    """Write *baseline* deterministically with trailing newline."""
    payload = {
        "max_lines_default": max_lines,
        "files": dict(sorted(baseline.items())),
    }
    baseline_path.parent.mkdir(parents=True, exist_ok=True)
    baseline_path.write_text(json.dumps(payload, indent=2) + "\n", encoding="utf-8")


def check_ratchet(
    repo_root: Path,
    baseline: dict[str, int],
    *,
    max_lines: int = MAX_FILE_LINES,
    strict_baseline: bool = False,
) -> list[str]:
    """Validate all production source files against *max_lines* and *baseline*."""
    violations: list[str] = []
    seen_files: dict[str, int] = {}
    for rel in iter_production_source_files(repo_root):
        key = rel.as_posix()
        lines = count_lines(repo_root / rel)
        seen_files[key] = lines
        ceiling = baseline.get(key, max_lines)
        if lines > ceiling:
            if key in baseline:
                violations.append(
                    f"{key}: {lines} lines exceeds ratcheted baseline ceiling {ceiling} "
                    "(decompose into smaller modules; net growth is prohibited)"
                )
            else:
                violations.append(
                    f"{key}: {lines} lines exceeds repository maximum {max_lines} "
                    "(split into focused <400-line modules per ADR-0016)"
                )
    if strict_baseline:
        for key, ceiling in sorted(baseline.items()):
            actual = seen_files.get(key)
            if actual is None:
                violations.append(
                    f"{key}: stale baseline entry for removed/excluded file "
                    "(run `python3 scripts/check_file_size_ratchet.py --tighten`)"
                )
            elif actual <= max_lines:
                violations.append(
                    f"{key}: {actual} lines is now <= {max_lines} but still baselined at {ceiling} "
                    "(run `python3 scripts/check_file_size_ratchet.py --tighten`)"
                )
            elif actual < ceiling:
                violations.append(
                    f"{key}: {actual} lines is below baseline ceiling {ceiling} "
                    "(run `python3 scripts/check_file_size_ratchet.py --tighten`)"
                )
    return violations


def check_baseline_changes(prior: dict[str, int], current: dict[str, int]) -> list[str]:
    return [
        f"{path}: baseline ceiling increased from {prior.get(path, MAX_FILE_LINES)} to {lines}"
        for path, lines in sorted(current.items())
        if lines > prior.get(path, MAX_FILE_LINES)
    ]


def read_git_baseline(root: Path, revision: str) -> dict[str, int] | None:
    commit = subprocess.check_output(
        ["git", "rev-parse", "--verify", "--end-of-options", f"{revision}^{{commit}}"],
        cwd=root,
        text=True,
    ).strip()
    path = DEFAULT_BASELINE_REL_PATH
    entries = subprocess.check_output(
        ["git", "ls-tree", "--name-only", commit, "--", path], cwd=root, text=True
    )
    if path not in entries.splitlines():
        return None
    document = subprocess.check_output(["git", "show", f"{commit}:{path}"], cwd=root, text=True)
    return parse_baseline(document, f"{commit}:{path}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Check repo-wide source file line-count ratchet.")
    parser.add_argument(
        "--root",
        type=Path,
        default=Path(__file__).resolve().parents[1],
        help="Repository root directory.",
    )
    parser.add_argument(
        "--baseline",
        type=Path,
        default=None,
        help="Path to baseline JSON (defaults to <root>/scripts/file-size-ratchet-baseline.json).",
    )
    parser.add_argument(
        "--init-baseline",
        action="store_true",
        help="Record current >800-line files into the baseline file.",
    )
    parser.add_argument(
        "--tighten",
        action="store_true",
        help="Ratchet existing baseline ceilings down to current line counts without adding new exceptions.",
    )
    parser.add_argument(
        "--base-ref", help="Reject new or increased baseline exceptions versus this Git commit."
    )
    parser.add_argument(
        "--strict-baseline",
        action="store_true",
        help="Reject stale or loose baseline entries so ceilings only shrink (DSH G.3).",
    )
    args = parser.parse_args(argv)
    if args.init_baseline and (args.tighten or args.base_ref):
        parser.error("--init-baseline may not be combined with --tighten or --base-ref")

    repo_root = args.root.resolve()
    baseline_path = (
        args.baseline.resolve()
        if args.baseline is not None
        else (repo_root / DEFAULT_BASELINE_REL_PATH)
    )

    if args.init_baseline:
        if baseline_path.exists():
            parser.error("baseline already exists; use --tighten to lower existing ceilings")
        baseline = compute_ratchet_baseline(repo_root, max_lines=MAX_FILE_LINES, ratchet_only=False)
        write_baseline(baseline_path, baseline, max_lines=MAX_FILE_LINES)
        print(f"Wrote {len(baseline)} ratcheted file ceilings to {baseline_path}")
        return 0

    if not baseline_path.is_file():
        parser.error(f"missing baseline: {baseline_path}")
    existing = load_baseline(baseline_path)
    if args.tighten:
        tightened = compute_ratchet_baseline(
            repo_root,
            existing_baseline=existing,
            max_lines=MAX_FILE_LINES,
            ratchet_only=True,
        )
        write_baseline(baseline_path, tightened, max_lines=MAX_FILE_LINES)
        print(f"Tightened baseline to {len(tightened)} entries at {baseline_path}")
        existing = tightened

    violations = check_ratchet(
        repo_root,
        existing,
        max_lines=MAX_FILE_LINES,
        strict_baseline=args.strict_baseline,
    )
    if args.base_ref:
        prior = read_git_baseline(repo_root, args.base_ref)
        if prior is not None:
            violations.extend(check_baseline_changes(prior, existing))
    if violations:
        print(f"File-size ratchet failed with {len(violations)} violation(s):", file=sys.stderr)
        for item in violations:
            print(f"  - {item}", file=sys.stderr)
        return 1

    print(
        f"File-size ratchet passed (default max={MAX_FILE_LINES} lines, "
        f"ratcheted legacy files={len(existing)})."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
