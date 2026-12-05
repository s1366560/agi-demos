"""Phase 4: external modules share the signed sandbox path, and the baseline does not assemble business packages."""

from __future__ import annotations

from pathlib import Path

import pytest

from src.infrastructure.plugins.v2.production_bundle import production_bundle_sources_v2

pytestmark = pytest.mark.unit

_ROOT = Path(__file__).resolve().parents[6]
_BUSINESS_PACKAGES = (
    "agent",
    "automation",
    "billing",
    "environments",
    "knowledge",
    "workspace",
)
_DESKTOP_SRC = _ROOT / "agi-stack/apps/desktop/src"


def test_production_bundle_does_not_assemble_migrated_business_packages() -> None:
    sources = production_bundle_sources_v2()
    module_refs = {
        module.module_ref for manifest in sources.bundle.manifests for module in manifest.modules
    }
    sources_on_disk = {
        module.artifact.source
        for manifest in sources.bundle.manifests
        for module in manifest.modules
    }
    profile_refs = {entry.module_ref for entry in sources.profile_source.layers[0].entries}
    profile_refs.update(
        entry.module_ref for layer in sources.bundle.layers for entry in layer.entries
    )
    for name in _BUSINESS_PACKAGES:
        assert f"builtin://memstack/package-application/{name}" not in module_refs
        assert f"builtin://memstack/package-application/{name}" not in profile_refs
        adapter = f"repo+python://plugins/business/{name}/backend/application_adapter.py"
        assert adapter not in sources_on_disk
        assert not (_ROOT / "plugins/business" / name / "backend/application_adapter.py").exists()
    plugin_ids = {manifest.plugin_id for manifest in sources.bundle.manifests}
    assert "memstack-runtime-kernel" in plugin_ids
    assert "memstack-computer-use" in plugin_ids
    kernel = (_ROOT / "config/plugin-manifests-v2/memstack-runtime-kernel.v2.json").read_text()
    profile = (_ROOT / "config/plugin-profiles/memstack-default.v2.yaml").read_text()
    assert "package-application" not in kernel
    assert "application_adapter.py" not in kernel
    assert "package-application" not in profile


def test_external_frontend_path_is_signed_sandbox_with_explicit_csp() -> None:
    rich_page = (_ROOT / "agi-stack/packages/plugin-slots/src/richPage.ts").read_text()
    frame = (_ROOT / "agi-stack/packages/plugin-slots/src/richPageFrame.js").read_text()
    outer = (_ROOT / "agi-stack/packages/plugin-slots/viteRichPageFrame.mjs").read_text()
    pages = (
        _ROOT / "agi-stack/packages/plugin-marketplace-ui/src/RichPackagePages.tsx"
    ).read_text()
    admission = (_ROOT / "src/infrastructure/plugins/v2/external_wasm_admission.py").read_text()
    commands = (_ROOT / "src/host/operations/tenant_commands.py").read_text()
    for policy in (rich_page, outer):
        assert "default-src 'none'" in policy
        assert "connect-src 'none'" in policy
        assert "font-src data:" in policy
        assert "img-src data:" in policy
    assert 'setAttribute("sandbox", "allow-scripts allow-forms")' in frame
    assert 'sandbox="allow-scripts allow-forms"' in pages
    assert "allow-same-origin" not in frame
    assert "external WASM execution supports only Python" in admission
    assert "c.permissions <= pkg.approved_permissions" in commands
    grants = (_ROOT / "src/infrastructure/plugins/v2/signed_optional_business_v2.py").read_text()
    assert "declared <= package.approved_permissions" in grants


def test_signed_builds_do_not_scrape_host_css() -> None:
    for relative in (
        "plugins/business/agent/ui/signed/build.mjs",
        "plugins/business/knowledge/ui/signed/build.mjs",
    ):
        source = (_ROOT / relative).read_text()
        assert "index.css" not in source
    assert "packageChrome.css" in (_ROOT / "plugins/business/agent/ui/signed/build.mjs").read_text()
    assert (
        "packageTheme.css" in (_ROOT / "plugins/business/knowledge/ui/signed/build.mjs").read_text()
    )
    for stylesheet in (
        _ROOT / "plugins/business/agent/ui/signed/packageChrome.css",
        _ROOT / "plugins/business/knowledge/ui/signed/packageTheme.css",
    ):
        text = stylesheet.read_text()
        assert "http://" not in text
        assert "https://" not in text


def test_host_entries_do_not_import_deleted_business_desktop_clients() -> None:
    vite = (_ROOT / "agi-stack/apps/desktop/electron.vite.config.ts").read_text()
    tsconfig = (_ROOT / "agi-stack/apps/desktop/tsconfig.json").read_text()
    assert "@business" not in vite
    assert "@business" not in tsconfig
    for entry in (
        _DESKTOP_SRC / "fullHost/main.tsx",
        _DESKTOP_SRC / "packageHost/main.tsx",
    ):
        assert "@business" not in _import_closure(entry)


def _import_closure(entry: Path) -> str:
    seen: set[Path] = set()
    pending = [entry]
    chunks: list[str] = []
    while pending:
        path = pending.pop()
        if path in seen or not path.is_file():
            continue
        seen.add(path)
        text = path.read_text(encoding="utf-8")
        chunks.append(text)
        for spec in _local_specifiers(text):
            pending.append(_resolve_relative(path, spec))
    return "\n".join(chunks)


def _local_specifiers(source: str) -> list[str]:
    specs: list[str] = []
    marker = "from '"
    start = 0
    while True:
        found = source.find(marker, start)
        if found < 0:
            break
        end = source.find("'", found + len(marker))
        if end < 0:
            break
        spec = source[found + len(marker) : end]
        if spec.startswith("."):
            specs.append(spec)
        start = end + 1
    return specs


def _resolve_relative(origin: Path, spec: str) -> Path:
    base = (origin.parent / spec).resolve()
    for candidate in (base, base.with_suffix(".ts"), base.with_suffix(".tsx")):
        if candidate.is_file():
            return candidate
    return base
