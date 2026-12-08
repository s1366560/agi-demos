#!/usr/bin/env python3
"""Generate developer-facing plugin documents from protocol-v2 artifacts."""

from __future__ import annotations

import argparse
import json
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Sequence, cast

ROOT = Path(__file__).resolve().parents[1]
if str(ROOT) not in sys.path:
    sys.path.insert(0, str(ROOT))

DEFAULT_CATALOG = ROOT / "shared/catalogs/plugin-module-catalog.v2.json"
DEFAULT_SERVICE_GRAPH = ROOT / "shared/graphs/plugin-service-dependencies.v2.json"
DEFAULT_EVENT_GRAPH = ROOT / "shared/graphs/plugin-events.v2.json"
DEFAULT_MANIFEST_DIR = ROOT / "config/plugin-manifests-v2"
DEFAULT_DOCS_DIR = ROOT / "docs/plugins"

TARGET_ORDER = ("python", "rust-server", "web", "desktop-sidecar", "desktop-renderer")


@dataclass(frozen=True)
class ServiceDeclaration:
    service: str
    version: str


@dataclass(frozen=True)
class ServiceRequirement:
    alias: str
    service: str
    version: str


@dataclass(frozen=True)
class EventDeclaration:
    event: str
    mode: str


@dataclass(frozen=True)
class PluginFacts:
    plugin_id: str
    version: str
    runtime: str
    trust: str
    permissions: tuple[str, ...]
    quota_count: int


@dataclass(frozen=True)
class ModuleFacts:
    module_ref: str
    plugin_id: str
    plugin_version: str
    targets: tuple[str, ...]
    entrypoint: str
    artifact_source: str
    artifact_digest: str
    contract_digest: str
    provides: tuple[ServiceDeclaration, ...]
    requires: tuple[ServiceRequirement, ...]
    emits: tuple[EventDeclaration, ...]
    handles: tuple[EventDeclaration, ...]
    config_fields: tuple[str, ...]
    config_required: frozenset[str]


@dataclass(frozen=True)
class ServiceFacts:
    service: str
    version: str
    providers: tuple[str, ...]
    consumers: tuple[str, ...]
    aliases: tuple[str, ...]
    edges: tuple[tuple[str, str], ...]


@dataclass(frozen=True)
class EventFacts:
    event: str
    mode: str
    emitters: tuple[str, ...]
    handlers: tuple[str, ...]
    edges: tuple[tuple[str, str], ...]


def _read_json(path: Path) -> dict[str, Any]:
    value = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(value, dict):
        raise ValueError(f"{path} must contain a JSON object")
    return cast("dict[str, Any]", value)


def _string(value: object, *, field: str) -> str:
    if not isinstance(value, str) or not value:
        raise ValueError(f"{field} must be a non-empty string")
    return value


def _list(value: object, *, field: str) -> list[Any]:
    if value is None:
        return []
    if not isinstance(value, list):
        raise ValueError(f"{field} must be a list")
    return value


def _mapping(value: object, *, field: str) -> Mapping[str, Any]:
    if value is None:
        return {}
    if not isinstance(value, dict):
        raise ValueError(f"{field} must be an object")
    return cast("Mapping[str, Any]", value)


def _target_sort_key(target: str) -> tuple[int, str]:
    try:
        return (TARGET_ORDER.index(target), target)
    except ValueError:
        return (len(TARGET_ORDER), target)


def _event_declarations(value: object, *, field: str) -> tuple[EventDeclaration, ...]:
    declarations = []
    for item in _list(value, field=field):
        entry = _mapping(item, field=field)
        declarations.append(
            EventDeclaration(
                event=_string(entry.get("event"), field=f"{field}.event"),
                mode=_string(entry.get("mode"), field=f"{field}.mode"),
            )
        )
    return tuple(sorted(declarations, key=lambda item: (item.event, item.mode)))


def load_manifests(manifest_dir: Path) -> dict[str, PluginFacts]:
    """Load package-level facts from the builtin manifest collection."""
    facts: dict[str, PluginFacts] = {}
    for path in sorted(manifest_dir.glob("*.v2.json")):
        manifest = _read_json(path)
        plugin_id = _string(manifest.get("plugin_id"), field=f"{path}.plugin_id")
        permissions = tuple(
            item
            for item in _list(manifest.get("permissions"), field=f"{path}.permissions")
            if isinstance(item, str)
        )
        quotas = _mapping(manifest.get("quotas"), field=f"{path}.quotas")
        facts[plugin_id] = PluginFacts(
            plugin_id=plugin_id,
            version=str(manifest.get("version", "unknown")),
            runtime=str(manifest.get("runtime", "unknown")),
            trust=str(manifest.get("trust", "unknown")),
            permissions=permissions,
            quota_count=len(quotas),
        )
    if not facts:
        raise ValueError(f"no plugin manifests found in {manifest_dir}")
    return facts


def load_modules(catalog: Mapping[str, Any]) -> dict[str, ModuleFacts]:
    """Load module-level facts from the generated module catalog."""
    raw_modules = _list(catalog.get("modules"), field="catalog.modules")
    modules: dict[str, ModuleFacts] = {}
    for raw_module in raw_modules:
        module = _mapping(raw_module, field="catalog.modules[]")
        module_ref = _string(module.get("module_ref"), field="module.module_ref")
        contract = _mapping(module.get("contract"), field=f"{module_ref}.contract")
        services = _mapping(contract.get("services"), field=f"{module_ref}.services")
        provides = tuple(
            sorted(
                (
                    ServiceDeclaration(
                        service=_string(item.get("service"), field="provides.service"),
                        version=_string(item.get("version"), field="provides.version"),
                    )
                    for item in (
                        _mapping(raw, field=f"{module_ref}.provides")
                        for raw in _list(services.get("provides"), field=f"{module_ref}.provides")
                    )
                ),
                key=lambda item: (item.service, item.version),
            )
        )
        requires = tuple(
            sorted(
                (
                    ServiceRequirement(
                        alias=_string(item.get("alias"), field="requires.alias"),
                        service=_string(item.get("service"), field="requires.service"),
                        version=_string(item.get("version"), field="requires.version"),
                    )
                    for item in (
                        _mapping(raw, field=f"{module_ref}.requires")
                        for raw in _list(services.get("requires"), field=f"{module_ref}.requires")
                    )
                ),
                key=lambda item: (item.alias, item.service, item.version),
            )
        )
        events = _mapping(contract.get("events"), field=f"{module_ref}.events")
        config_schema = _mapping(
            contract.get("config_schema"), field=f"{module_ref}.config_schema"
        )
        config_properties = _mapping(
            config_schema.get("properties"), field=f"{module_ref}.config_schema.properties"
        )
        config_required = frozenset(
            item
            for item in _list(
                config_schema.get("required"), field=f"{module_ref}.config_schema.required"
            )
            if isinstance(item, str)
        )
        targets = tuple(
            sorted(
                {
                    item
                    for item in _list(module.get("targets"), field=f"{module_ref}.targets")
                    if isinstance(item, str)
                },
                key=_target_sort_key,
            )
        )
        artifact = _mapping(module.get("artifact"), field=f"{module_ref}.artifact")
        module_facts = ModuleFacts(
            module_ref=module_ref,
            plugin_id=_string(module.get("plugin_id"), field=f"{module_ref}.plugin_id"),
            plugin_version=str(module.get("plugin_version", "unknown")),
            targets=targets,
            entrypoint=str(module.get("entrypoint", "")),
            artifact_source=str(artifact.get("source", "")),
            artifact_digest=str(artifact.get("digest", "")),
            contract_digest=str(module.get("contract_digest", "")),
            provides=provides,
            requires=requires,
            emits=_event_declarations(events.get("emits"), field=f"{module_ref}.events.emits"),
            handles=_event_declarations(
                events.get("handles"), field=f"{module_ref}.events.handles"
            ),
            config_fields=tuple(sorted(config_properties)),
            config_required=config_required,
        )
        if module_ref in modules:
            raise ValueError(f"duplicate module_ref: {module_ref}")
        modules[module_ref] = module_facts
    if not modules:
        raise ValueError("catalog contains no modules")
    return modules


def load_services(
    graph: Mapping[str, Any], modules: Mapping[str, ModuleFacts]
) -> dict[tuple[str, str], ServiceFacts]:
    """Load service provider/consumer facts from the generated service graph."""
    providers: dict[tuple[str, str], set[str]] = {}
    consumers: dict[tuple[str, str], set[str]] = {}
    aliases: dict[tuple[str, str], set[str]] = {}
    pairs: dict[tuple[str, str], set[tuple[str, str]]] = {}
    for raw_node in _list(graph.get("nodes"), field="service_graph.nodes"):
        node = _mapping(raw_node, field="service_graph.nodes[]")
        key = (
            _string(node.get("service"), field="service node.service"),
            _string(node.get("version"), field="service node.version"),
        )
        module_ref = _string(node.get("module_ref"), field="service node.module_ref")
        role = _string(node.get("role"), field="service node.role")
        providers.setdefault(key, set())
        consumers.setdefault(key, set())
        aliases.setdefault(key, set())
        pairs.setdefault(key, set())
        if role == "provider":
            providers[key].add(module_ref)
        elif role == "consumer":
            consumers[key].add(module_ref)
        else:
            raise ValueError(f"unknown service role {role} for {module_ref}")
    for raw_edge in _list(graph.get("edges"), field="service_graph.edges"):
        edge = _mapping(raw_edge, field="service_graph.edges[]")
        key = (
            _string(edge.get("service"), field="service edge.service"),
            _string(edge.get("version"), field="service edge.version"),
        )
        provider_ref = _string(edge.get("provider_module_ref"), field="service edge.provider")
        consumer_ref = _string(edge.get("consumer_module_ref"), field="service edge.consumer")
        providers.setdefault(key, set()).add(provider_ref)
        consumers.setdefault(key, set()).add(consumer_ref)
        pairs.setdefault(key, set()).add((provider_ref, consumer_ref))
        aliases.setdefault(key, set()).add(
            _string(edge.get("alias"), field="service edge.alias")
        )
    referenced = {ref for refs in (*providers.values(), *consumers.values()) for ref in refs}
    missing = sorted(referenced - set(modules))
    if missing:
        raise ValueError(f"service graph references unknown modules: {', '.join(missing[:3])}")
    facts = {
        key: ServiceFacts(
            service=key[0],
            version=key[1],
            providers=tuple(sorted(providers[key])),
            consumers=tuple(sorted(consumers[key])),
            aliases=tuple(sorted(aliases[key])),
            edges=tuple(sorted(pairs[key])),
        )
        for key in providers
    }
    return dict(sorted(facts.items(), key=lambda item: (item[0][0], item[0][1])))


def load_events(
    graph: Mapping[str, Any], modules: Mapping[str, ModuleFacts]
) -> dict[str, EventFacts]:
    """Load event producer/consumer facts from the generated event graph."""
    modes: dict[str, set[str]] = {}
    emitters: dict[str, set[str]] = {}
    handlers: dict[str, set[str]] = {}
    pairs: dict[str, set[tuple[str, str]]] = {}
    for raw_node in _list(graph.get("nodes"), field="event_graph.nodes"):
        node = _mapping(raw_node, field="event_graph.nodes[]")
        event = _string(node.get("event"), field="event node.event")
        module_ref = _string(node.get("module_ref"), field="event node.module_ref")
        role = _string(node.get("role"), field="event node.role")
        modes.setdefault(event, set()).add(
            _string(node.get("mode"), field="event node.mode")
        )
        emitters.setdefault(event, set())
        handlers.setdefault(event, set())
        pairs.setdefault(event, set())
        if role == "emitter":
            emitters[event].add(module_ref)
        elif role == "handler":
            handlers[event].add(module_ref)
        else:
            raise ValueError(f"unknown event role {role} for {module_ref}")
    for raw_edge in _list(graph.get("edges"), field="event_graph.edges"):
        edge = _mapping(raw_edge, field="event_graph.edges[]")
        event = _string(edge.get("event"), field="event edge.event")
        modes.setdefault(event, set()).add(
            _string(edge.get("mode"), field="event edge.mode")
        )
        emitter_ref = _string(edge.get("emitter_module_ref"), field="event edge.emitter")
        handler_ref = _string(edge.get("handler_module_ref"), field="event edge.handler")
        emitters.setdefault(event, set()).add(emitter_ref)
        handlers.setdefault(event, set()).add(handler_ref)
        pairs.setdefault(event, set()).add((emitter_ref, handler_ref))
    missing = sorted(
        {ref for refs in (*emitters.values(), *handlers.values()) for ref in refs} - set(modules)
    )
    if missing:
        raise ValueError(f"event graph references unknown modules: {', '.join(missing[:3])}")
    facts = {
        event: EventFacts(
            event=event,
            mode=", ".join(sorted(modes[event])),
            emitters=tuple(sorted(emitters[event])),
            handlers=tuple(sorted(handlers[event])),
            edges=tuple(sorted(pairs[event])),
        )
        for event in modes
    }
    return dict(sorted(facts.items()))


def _escape(value: object) -> str:
    return str(value).replace("|", "\\|").replace("\n", " ")


def _code(value: object) -> str:
    text = _escape(value)
    return f"`{text}`" if text else "—"


def _codes(values: Sequence[str]) -> str:
    if not values:
        return "—"
    return ", ".join(_code(value) for value in values)


def _join(values: Sequence[str]) -> str:
    return ", ".join(values) if values else "—"


def _counted(count: int, singular: str, plural: str | None = None) -> str:
    word = singular if count == 1 else (plural or f"{singular}s")
    return f"{count} {word}"


def _service_count_cell(module: ModuleFacts) -> str:
    return f"P: {len(module.provides)}; R: {len(module.requires)}"


def _event_count_cell(module: ModuleFacts) -> str:
    return f"E: {len(module.emits)}; H: {len(module.handles)}"


def _config_cell(module: ModuleFacts) -> str:
    if not module.config_fields:
        return "—"
    return ", ".join(
        f"`{field}`{'*' if field in module.config_required else ''}"
        for field in module.config_fields
    )


def _display_path(path: Path) -> str:
    try:
        return path.resolve().relative_to(ROOT).as_posix()
    except ValueError:
        return path.as_posix()


def _header(title: str, source_paths: Sequence[Path]) -> str:
    sources = ", ".join(f"`{_display_path(path)}`" for path in source_paths)
    return (
        f"# {title}\n\n"
        "<!-- Generated by scripts/generate_plugin_docs_v2.py; do not edit by hand. -->\n\n"
        f"Sources: {sources}. Regenerate with `make plugin-docs`; verify with "
        "`make plugin-docs-check`.\n\n"
        "This is developer documentation generated from protocol-v2 artifacts, not acceptance "
        "evidence. The contract gate and executable tests remain authoritative.\n\n"
    )


def _plugin_rows(
    modules: Mapping[str, ModuleFacts], plugins: Mapping[str, PluginFacts]
) -> list[tuple[str, str, str, str, int, str, int]]:
    rows: list[tuple[str, str, str, str, int, str, int]] = []
    for plugin_id in sorted({module.plugin_id for module in modules.values()}):
        plugin = plugins.get(plugin_id)
        plugin_modules = [module for module in modules.values() if module.plugin_id == plugin_id]
        targets = sorted(
            {target for module in plugin_modules for target in module.targets},
            key=_target_sort_key,
        )
        rows.append(
            (
                plugin_id,
                plugin.version if plugin is not None else plugin_modules[0].plugin_version,
                plugin.trust if plugin is not None else "unknown",
                plugin.runtime if plugin is not None else "unknown",
                len(plugin_modules),
                _join(targets),
                len(plugin.permissions) if plugin is not None else 0,
            )
        )
    return rows


def render_catalog(
    modules: Mapping[str, ModuleFacts],
    plugins: Mapping[str, PluginFacts],
    catalog: Mapping[str, Any],
    service_count: int,
    event_count: int,
    catalog_path: Path,
    service_graph_path: Path,
    event_graph_path: Path,
) -> str:
    by_target: dict[str, int] = {}
    for module in modules.values():
        for target in module.targets:
            by_target[target] = by_target.get(target, 0) + 1
    target_summary = ", ".join(
        f"`{target}` {count}"
        for target, count in sorted(by_target.items(), key=lambda item: _target_sort_key(item[0]))
    )
    lines = [
        _header(
            "Plugin Module Catalog V2",
            (catalog_path, service_graph_path, event_graph_path),
        ),
        "## Summary\n\n",
        f"- {_counted(len(modules), 'module')} across "
        f"{_counted(len({module.plugin_id for module in modules.values()}), 'plugin')}.\n",
        f"- Targets: {target_summary}.\n",
        f"- {_counted(service_count, 'declared service')} and "
        f"{_counted(event_count, 'declared event')} in module contracts.\n",
        f"- Catalog digest: `{_escape(catalog.get('catalog_digest', 'unknown'))}`.\n\n",
        "## Plugins\n\n",
        "| Plugin | Version | Trust | Runtime | Modules | Targets | Permissions |\n",
        "| --- | --- | --- | --- | ---: | --- | ---: |\n",
    ]
    for plugin_id, version, trust, runtime, module_count, targets, permission_count in (
        _plugin_rows(modules, plugins)
    ):
        lines.append(
            f"| {_code(plugin_id)} | {_escape(version)} | {_escape(trust)} | "
            f"{_escape(runtime)} | {module_count} | {_escape(targets)} | "
            f"{permission_count} |\n"
        )
    lines.append(
        "\n`Permissions` is the number of approved permissions declared by the package "
        "manifest; module-level artifacts and contract digests remain in the generated "
        "catalog JSON.\n\n"
    )
    for target in sorted(by_target, key=_target_sort_key):
        target_modules = sorted(
            (module for module in modules.values() if target in module.targets),
            key=lambda module: module.module_ref,
        )
        lines.extend(
            [
                f"## Target: `{target}`\n\n",
                "| Module | Plugin | Services (P/R) | Events (E/H) | Config |\n",
                "| --- | --- | --- | --- | --- |\n",
            ]
        )
        for module in target_modules:
            lines.append(
                f"| {_code(module.module_ref)} | {_code(module.plugin_id)} | "
                f"{_service_count_cell(module)} | {_event_count_cell(module)} | "
                f"{_config_cell(module)} |\n"
            )
    lines.append(
        "\nEntrypoints and artifact digests are in the manifest collection; this index "
        "focuses on contract shape. Use [services.md](services.md) and [events.md](events.md) "
        "for exact service and event names.\n"
    )
    return "".join(lines).rstrip() + "\n"


def render_services(
    services: Mapping[tuple[str, str], ServiceFacts],
    modules: Mapping[str, ModuleFacts],
    catalog_path: Path,
    service_graph_path: Path,
) -> str:
    provider_roles = sum(len(facts.providers) for facts in services.values())
    consumer_roles = sum(len(facts.consumers) for facts in services.values())
    lines = [
        _header("Plugin Services V2", (catalog_path, service_graph_path)),
        "## Summary\n\n",
        f"- "
        f"{_counted(len(services), 'declared service identity', 'declared service identities')}.\n",
        f"- {_counted(provider_roles, 'provider role')}.\n",
        f"- {_counted(consumer_roles, 'consumer role')}.\n\n",
        "## Service Index\n\n",
        "| Service | Version | Providers | Consumers | Aliases |\n",
        "| --- | --- | --- | --- | --- |\n",
    ]
    for facts in services.values():
        lines.append(
            f"| {_code(facts.service)} | {_escape(facts.version)} | "
            f"{_codes(facts.providers)} | {_codes(facts.consumers)} | "
            f"{_codes(facts.aliases)} |\n"
        )
    lines.extend(
        [
            "\n## Plugin Summary\n\n",
            "| Plugin | Provides | Consumes | Aliases |\n",
            "| --- | ---: | ---: | ---: |\n",
        ]
    )
    for plugin_id in sorted({module.plugin_id for module in modules.values()}):
        plugin_modules = [module for module in modules.values() if module.plugin_id == plugin_id]
        provides = sum(len(module.provides) for module in plugin_modules)
        requires = sum(len(module.requires) for module in plugin_modules)
        aliases = sum(len({item.alias for item in module.requires}) for module in plugin_modules)
        lines.append(f"| {_code(plugin_id)} | {provides} | {requires} | {aliases} |\n")
    lines.append(
        "\nModule refs are exact. Use [catalog.md](catalog.md) for each module's target, "
        "plugin and config fields.\n"
    )
    return "".join(lines).rstrip() + "\n"


def render_events(
    events: Mapping[str, EventFacts],
    modules: Mapping[str, ModuleFacts],
    catalog_path: Path,
    event_graph_path: Path,
) -> str:
    by_mode: dict[str, int] = {}
    for facts in events.values():
        for mode in facts.mode.split(", "):
            by_mode[mode] = by_mode.get(mode, 0) + 1
    mode_summary = ", ".join(
        f"`{mode}` {count}" for mode, count in sorted(by_mode.items())
    )
    lines = [
        _header("Plugin Events V2", (catalog_path, event_graph_path)),
        "## Summary\n\n",
        f"- {_counted(len(events), 'declared event')}.\n",
        f"- Modes: {mode_summary}.\n\n",
        "## Event Index\n\n",
        "| Event | Mode | Emitters | Handlers |\n",
        "| --- | --- | --- | --- |\n",
    ]
    for facts in events.values():
        lines.append(
            f"| {_code(facts.event)} | {_code(facts.mode)} | "
            f"{_codes(facts.emitters)} | {_codes(facts.handlers)} |\n"
        )
    lines.extend(
        [
            "\n## Plugin Summary\n\n",
            "| Plugin | Emits | Handles |\n",
            "| --- | ---: | ---: |\n",
        ]
    )
    for plugin_id in sorted({module.plugin_id for module in modules.values()}):
        plugin_modules = [module for module in modules.values() if module.plugin_id == plugin_id]
        emits = sum(len(module.emits) for module in plugin_modules)
        handles = sum(len(module.handles) for module in plugin_modules)
        lines.append(f"| {_code(plugin_id)} | {emits} | {handles} |\n")
    lines.append(
        "\nAn event's dispatch mode is part of its contract. A module that handles a "
        "waterfall event must delegate through the event contract; a bail/serial handler is "
        "a decision point.\n"
    )
    return "".join(lines).rstrip() + "\n"


def _plugin_for(module_ref: str, modules: Mapping[str, ModuleFacts]) -> str:
    return modules[module_ref].plugin_id


def render_dependencies(
    modules: Mapping[str, ModuleFacts],
    services: Mapping[tuple[str, str], ServiceFacts],
    events: Mapping[str, EventFacts],
    catalog_path: Path,
    service_graph_path: Path,
    event_graph_path: Path,
) -> str:
    service_edges: dict[tuple[str, str], set[str]] = {}
    event_edges: dict[tuple[str, str], set[str]] = {}
    for facts in services.values():
        for provider, consumer in facts.edges:
            key = (_plugin_for(consumer, modules), _plugin_for(provider, modules))
            service_edges.setdefault(key, set()).add(facts.service)
    for facts in events.values():
        for emitter, handler in facts.edges:
            key = (_plugin_for(emitter, modules), _plugin_for(handler, modules))
            event_edges.setdefault(key, set()).add(facts.event)
    internal_service = sum(1 for key in service_edges if key[0] == key[1])
    cross_service = len(service_edges) - internal_service
    internal_event = sum(1 for key in event_edges if key[0] == key[1])
    cross_event = len(event_edges) - internal_event
    module_service_edges = sum(len(facts.consumers) for facts in services.values())
    module_event_edges = sum(len(facts.handlers) for facts in events.values())
    lines = [
        _header(
            "Plugin Dependency V2",
            (catalog_path, service_graph_path, event_graph_path),
        ),
        "## Summary\n\n",
        f"- {len(service_edges)} plugin service edge group"
        f"{'' if len(service_edges) == 1 else 's'} "
        f"({internal_service} internal, {cross_service} cross-plugin); "
        f"{module_service_edges} module-level service edges.\n",
        f"- {len(event_edges)} plugin event edge group"
        f"{'' if len(event_edges) == 1 else 's'} "
        f"({internal_event} internal, {cross_event} cross-plugin); "
        f"{module_event_edges} module-level event edges.\n\n",
        "## Plugin Summary\n\n",
        "| Plugin | Modules | Provides | Requires | Emits | Handles | Cross-Plugin |\n",
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: |\n",
    ]
    plugin_ids = sorted({module.plugin_id for module in modules.values()})
    for plugin_id in plugin_ids:
        plugin_modules = [module for module in modules.values() if module.plugin_id == plugin_id]
        provides = sum(len(module.provides) for module in plugin_modules)
        requires = sum(len(module.requires) for module in plugin_modules)
        emits = sum(len(module.emits) for module in plugin_modules)
        handles = sum(len(module.handles) for module in plugin_modules)
        cross = sum(
            1
            for key in (*service_edges, *event_edges)
            if (key[0] == plugin_id and key[1] != plugin_id)
            or (key[1] == plugin_id and key[0] != plugin_id)
        )
        lines.append(
            f"| {_code(plugin_id)} | {len(plugin_modules)} | {provides} | {requires} | "
            f"{emits} | {handles} | {cross} |\n"
        )
    lines.extend(
        [
            "\n## Service Edge Groups\n\n",
            "| Consumer plugin | Provider plugin | Services | Scope |\n",
            "| --- | --- | ---: | --- |\n",
        ]
    )
    for key in sorted(service_edges):
        scope = "internal" if key[0] == key[1] else "cross-plugin"
        lines.append(
            f"| {_code(key[0])} | {_code(key[1])} | {len(service_edges[key])} | {scope} |\n"
        )
    lines.extend(
        [
            "\n## Event Edge Groups\n\n",
            "| Emitter plugin | Handler plugin | Events | Scope |\n",
            "| --- | --- | ---: | --- |\n",
        ]
    )
    for key in sorted(event_edges):
        scope = "internal" if key[0] == key[1] else "cross-plugin"
        lines.append(
            f"| {_code(key[0])} | {_code(key[1])} | {len(event_edges[key])} | {scope} |\n"
        )
    lines.extend(
        [
            "\n## Module Hotspots\n\n",
            "Modules with the most declared outbound and inbound contract roles. This is a "
            "review aid for the physical split, not a quality score.\n\n",
            "| Module | Plugin | Provides | Requires | Emits | Handles |\n",
            "| --- | --- | ---: | ---: | ---: | ---: |\n",
        ]
    )
    ranked = sorted(
        modules.values(),
        key=lambda module: (
            -sum(
                (
                    len(module.provides),
                    len(module.requires),
                    len(module.emits),
                    len(module.handles),
                )
            ),
            module.module_ref,
        ),
    )[:20]
    for module in ranked:
        lines.append(
            f"| {_code(module.module_ref)} | {_code(module.plugin_id)} | "
            f"{len(module.provides)} | {len(module.requires)} | {len(module.emits)} | "
            f"{len(module.handles)} |\n"
        )
    if not cross_service and not cross_event:
        lines.append(
            "\nThe builtin composition currently has no cross-plugin service or event edges: "
            "each package owns its modules. As business packages migrate, regenerate this "
            "document and review every new cross-plugin edge as a contract, not an import.\n"
        )
    else:
        lines.append(
            "\nCross-plugin edges are package contracts. They must be declared in both "
            "manifests and resolved by the runtime; they are not direct imports.\n"
        )
    return "".join(lines).rstrip() + "\n"


def render_documents(
    *,
    catalog_path: Path = DEFAULT_CATALOG,
    service_graph_path: Path = DEFAULT_SERVICE_GRAPH,
    event_graph_path: Path = DEFAULT_EVENT_GRAPH,
    manifest_dir: Path = DEFAULT_MANIFEST_DIR,
) -> dict[str, str]:
    """Render all developer documents without writing them."""
    catalog = _read_json(catalog_path)
    plugins = load_manifests(manifest_dir)
    modules = load_modules(catalog)
    services = load_services(_read_json(service_graph_path), modules)
    events = load_events(_read_json(event_graph_path), modules)
    return {
        "catalog.md": render_catalog(
            modules,
            plugins,
            catalog,
            len(services),
            len(events),
            catalog_path,
            service_graph_path,
            event_graph_path,
        ),
        "services.md": render_services(services, modules, catalog_path, service_graph_path),
        "events.md": render_events(events, modules, catalog_path, event_graph_path),
        "dependencies.md": render_dependencies(
            modules, services, events, catalog_path, service_graph_path, event_graph_path
        ),
    }


def write_documents(docs_dir: Path, documents: Mapping[str, str]) -> None:
    docs_dir.mkdir(parents=True, exist_ok=True)
    for name, text in sorted(documents.items()):
        (docs_dir / name).write_text(text, encoding="utf-8")


def check_documents(docs_dir: Path, documents: Mapping[str, str]) -> tuple[Path, ...]:
    stale = []
    for name, text in sorted(documents.items()):
        path = docs_dir / name
        if not path.is_file() or path.read_text(encoding="utf-8") != text:
            stale.append(path)
    return tuple(stale)


def main(argv: Sequence[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true", help="fail when documents are stale")
    parser.add_argument("--catalog", type=Path, default=DEFAULT_CATALOG)
    parser.add_argument("--service-graph", type=Path, default=DEFAULT_SERVICE_GRAPH)
    parser.add_argument("--event-graph", type=Path, default=DEFAULT_EVENT_GRAPH)
    parser.add_argument("--manifests", type=Path, default=DEFAULT_MANIFEST_DIR)
    parser.add_argument("--docs-dir", type=Path, default=DEFAULT_DOCS_DIR)
    args = parser.parse_args(argv)
    documents = render_documents(
        catalog_path=args.catalog,
        service_graph_path=args.service_graph,
        event_graph_path=args.event_graph,
        manifest_dir=args.manifests,
    )
    if args.check:
        stale = check_documents(args.docs_dir, documents)
        if stale:
            for path in stale:
                print(f"stale or missing plugin doc: {_display_path(path)}", file=sys.stderr)
            print("run `make plugin-docs` and commit the result", file=sys.stderr)
            return 1
        print(f"plugin docs up to date: {len(documents)} files")
        return 0
    write_documents(args.docs_dir, documents)
    print(f"wrote {len(documents)} plugin docs to {_display_path(args.docs_dir)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
