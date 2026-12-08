#!/usr/bin/env python3
"""Verify 100% leaf-key symmetry across paired en-US / zh-CN locale catalogs."""

from __future__ import annotations

import json
import sys
from pathlib import Path

LOCALE_PAIRS: tuple[tuple[str, str], ...] = (
    ("web/src/locales/en-US.json", "web/src/locales/zh-CN.json"),
    ("web/src/projectPackages/locales/en-US.json", "web/src/projectPackages/locales/zh-CN.json"),
    (
        "plugins/business/agent/ui/web/locales/en-US.json",
        "plugins/business/agent/ui/web/locales/zh-CN.json",
    ),
    (
        "agi-stack/apps/desktop/src/locales/en-US.json",
        "agi-stack/apps/desktop/src/locales/zh-CN.json",
    ),
)


def flatten_keys(node: object, prefix: str = "") -> set[str]:
    if not isinstance(node, dict):
        return {prefix} if prefix else set()
    keys: set[str] = set()
    for key, value in node.items():
        next_key = f"{prefix}.{key}" if prefix else str(key)
        if isinstance(value, dict):
            keys.update(flatten_keys(value, next_key))
        else:
            keys.add(next_key)
    return keys


def main() -> int:
    repo_root = Path(__file__).resolve().parents[1]
    errors: list[str] = []
    for en_rel, zh_rel in LOCALE_PAIRS:
        en_path = repo_root / en_rel
        zh_path = repo_root / zh_rel
        if not en_path.is_file() or not zh_path.is_file():
            errors.append(f"Missing locale pair: {en_rel} / {zh_rel}")
            continue
        en_keys = flatten_keys(json.loads(en_path.read_text(encoding="utf-8")))
        zh_keys = flatten_keys(json.loads(zh_path.read_text(encoding="utf-8")))
        only_en = sorted(en_keys - zh_keys)
        only_zh = sorted(zh_keys - en_keys)
        if only_en:
            errors.append(f"{zh_rel} missing {len(only_en)} key(s) from {en_rel}: {only_en[:10]}")
        if only_zh:
            errors.append(f"{en_rel} missing {len(only_zh)} key(s) from {zh_rel}: {only_zh[:10]}")
    if errors:
        print("Locale symmetry check failed:", file=sys.stderr)
        for item in errors:
            print(f"  - {item}", file=sys.stderr)
        return 1
    print(f"Locale symmetry check passed ({len(LOCALE_PAIRS)} locale pairs).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
