"""Preview a protocol-v2 plugin profile locally, without loading plugin code."""

from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

from src.domain.model.plugins.generated_v2 import DataPlaneTargetV2, ScopeKindV2, ScopeV2
from src.infrastructure.plugins.v2.composer import (
    load_plugin_manifests_v2,
    load_profile_document_v2,
)
from src.infrastructure.plugins.v2.profile_inspection import (
    ProfileInspectionInputV2,
    describe_profile_v2,
    diff_profile_v2,
    inspectable_layered_profile_v2,
    inspectable_profile_v2,
)
from src.infrastructure.plugins.v2.protocol import (
    parse_bundle_manifest_v2,
    parse_desired_bundle_set_v2,
    parse_profile_snapshot_v2,
    parse_profile_source_v2,
)
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error

_DEFAULT_MANIFEST = (
    Path(__file__).resolve().parents[1]
    / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json"
)


def _read_json(path: Path) -> object:
    return json.loads(path.read_text(encoding="utf-8"))


def _proposed(
    parser: argparse.ArgumentParser, args: argparse.Namespace
) -> ProfileInspectionInputV2:
    layered_options = (
        args.profile_source or args.bundle or args.tenant or args.project or args.session
    )
    if args.profile:
        if layered_options:
            parser.error("layer and scope options require --desired-set")
        return inspectable_profile_v2(
            load_profile_document_v2(args.profile),
            load_plugin_manifests_v2(args.manifest or (_DEFAULT_MANIFEST,)),
            generation=1 if args.generation is None else args.generation,
        )
    if args.profile_source is None or args.manifest or args.generation is not None:
        parser.error(
            "--desired-set requires --profile-source and takes its own manifests and revision"
        )
    if (args.session and not args.project) or (args.project and not args.tenant):
        parser.error("--session requires --project; --project requires --tenant")
    kind = (
        ScopeKindV2.SESSION
        if args.session
        else ScopeKindV2.PROJECT
        if args.project
        else ScopeKindV2.TENANT
        if args.tenant
        else ScopeKindV2.ROOT
    )
    scope = ScopeV2(
        kind=kind, tenant_id=args.tenant, project_id=args.project, session_id=args.session
    )
    return inspectable_layered_profile_v2(
        desired=parse_desired_bundle_set_v2(_read_json(args.desired_set)),
        source=parse_profile_source_v2(_read_json(args.profile_source)),
        bundles=tuple(parse_bundle_manifest_v2(_read_json(path)) for path in args.bundle),
        scope=scope,
    )


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subcommands = parser.add_subparsers(dest="command", required=True)
    for name in ("plan", "diff"):
        subcommand = subcommands.add_parser(name)
        proposed = subcommand.add_mutually_exclusive_group(required=True)
        proposed.add_argument("--profile", type=Path, help="local v2 profile YAML or JSON")
        proposed.add_argument("--desired-set", type=Path, help="local DesiredBundleSetV2 JSON")
        subcommand.add_argument("--manifest", type=Path, action="append", default=[])
        subcommand.add_argument("--generation", type=int)
        subcommand.add_argument("--profile-source", type=Path)
        subcommand.add_argument("--bundle", type=Path, action="append", default=[])
        subcommand.add_argument("--tenant")
        subcommand.add_argument("--project")
        subcommand.add_argument("--session")
        subcommand.add_argument(
            "--target", type=DataPlaneTargetV2, default=DataPlaneTargetV2.PYTHON
        )
        if name == "diff":
            against = subcommand.add_mutually_exclusive_group(required=True)
            against.add_argument("--against-profile", type=Path)
            against.add_argument("--against-snapshot", type=Path)
            subcommand.add_argument("--against-manifest", type=Path, action="append", default=[])

    args = parser.parse_args(argv)
    try:
        proposed_profile = _proposed(parser, args)
        result: dict[str, Any]
        if args.command == "diff":
            if args.against_snapshot:
                if args.against_manifest:
                    parser.error("--against-manifest requires --against-profile")
                baseline = ProfileInspectionInputV2(
                    snapshot=parse_profile_snapshot_v2(_read_json(args.against_snapshot))
                )
            else:
                baseline = inspectable_profile_v2(
                    load_profile_document_v2(args.against_profile),
                    load_plugin_manifests_v2(
                        args.against_manifest or args.manifest or (_DEFAULT_MANIFEST,)
                    ),
                    generation=proposed_profile.snapshot.generation,
                )
            result = diff_profile_v2(baseline, proposed_profile, args.target)
        else:
            result = describe_profile_v2(proposed_profile, args.target)
    except (OSError, ValueError, RuntimeV2Error) as error:
        # Parser/preflight error messages can contain raw values or absolute paths.
        print(
            f"profile inspection failed: {getattr(error, 'code', 'input_error')}", file=sys.stderr
        )
        return 2
    print(json.dumps(result, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
