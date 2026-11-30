"""Web, desktop, and the backend share the production signed-page contract."""

from pathlib import Path

import pytest

from src.host.runtime.production_contract import (
    GUEST_COMMANDS_PER_SCOPE,
    HOST_ABI,
    PAGE_COMMAND_PAYLOAD_BYTES,
    PAGE_CONNECT_SRC,
    PAGE_INFLIGHT_REQUESTS,
    assert_backend_contract,
)

pytestmark = pytest.mark.unit

ROOT = Path(__file__).resolve().parents[4]
ABI = ", ".join(str(part) for part in HOST_ABI)
PRODUCTION_ROOTS = (
    ("web/index.html", "/src/projectPackages/main.tsx"),
    ("web/src/projectPackages/main.tsx", "ProjectPackagesApp"),
    ("web/src/fullHost/FullWorkbench.tsx", "ProjectBusinessRoute"),
    ("agi-stack/apps/desktop/index.html", "/src/packageHost/main.tsx"),
    ("agi-stack/apps/desktop/src/packageHost/main.tsx", "RichPackagePages"),
    ("agi-stack/apps/desktop/src/fullHost/FullWorkbench.tsx", "DesktopPackageWorkbench"),
)


def test_backend_boot_contract_matches_the_running_host() -> None:
    assert_backend_contract()


def test_clients_agree_on_the_signed_page_production_contract() -> None:
    bridge = (ROOT / "agi-stack/packages/plugin-slots/src/richPageBridge.ts").read_text()
    page = (ROOT / "agi-stack/packages/plugin-slots/src/richPage.ts").read_text()
    rust = (
        ROOT / "agi-stack/crates/plugin-host/src/protocol_v2/signed_archive/compatibility.rs"
    ).read_text()
    if f"pending.size >= {PAGE_INFLIGHT_REQUESTS}" not in bridge:
        pytest.fail("page bridge in-flight cap drifted from the production contract")
    if str(PAGE_COMMAND_PAYLOAD_BYTES) not in bridge:
        pytest.fail("page command payload cap drifted from the production contract")
    if f"connect-src '{PAGE_CONNECT_SRC}'" not in page:
        pytest.fail("signed page connect-src drifted from the production contract")
    if f"const HOST_ABI: [u32; 3] = [{ABI}];" not in rust:
        pytest.fail("desktop host ABI drifted from the production contract")
    if str(GUEST_COMMANDS_PER_SCOPE) != str(PAGE_INFLIGHT_REQUESTS):
        pytest.fail("guest and page command caps diverged")
    for relative, marker in PRODUCTION_ROOTS:
        source = (ROOT / relative).read_text()
        if marker not in source or "RendererPluginRuntimeV2" in source:
            pytest.fail(f"{relative} is not the signed-page production path")


def test_backend_contract_fails_closed_when_the_guest_cap_drifts(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    import src.host.runtime.guest_commands as guest

    monkeypatch.setattr(guest, "GUEST_COMMANDS_PER_USER_PROJECT", 8)
    with pytest.raises(RuntimeError, match="guest command cap"):
        assert_backend_contract()
