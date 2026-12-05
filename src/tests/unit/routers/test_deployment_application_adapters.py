"""A package can resolve only its own capabilities in the pinned deployment generation."""

import pytest

from src.host.operations import deployment_adapters
from src.infrastructure.plugins.v2.signed_optional_business_v2 import (
    OptionalBusinessError,
    ScopeBindingV2,
    TenantBindingV2,
)
from src.tests.unit.routers.test_signed_tenant_account import account_app as _account_app

account_app = _account_app
pytestmark = pytest.mark.unit


async def test_production_generation_has_no_first_party_in_process_adapter(
    account_app, monkeypatch
):
    """Migrated business packages are not host-realm providers in the production generation."""
    runtime = account_app.state.platform_plugin_runtime_v2
    monkeypatch.setattr(
        deployment_adapters, "current_generation_v2", lambda: runtime.manager.current
    )
    project = ScopeBindingV2(tenant_id="t", project_id="p")
    tenant = TenantBindingV2(tenant_id="t")
    resolve = deployment_adapters.resolve_application_operation
    for package, binding, capability in (
        ("memstack-automation", project, "app.automation.playbooks.read"),
        ("memstack-billing", tenant, "app.billing.account.read"),
        ("memstack-environments", tenant, "app.environments.inventory.read"),
        ("memstack-knowledge", project, "app.knowledge.memories.write"),
        ("memstack-workspace", project, "app.workspace.directory.read"),
        ("memstack-agent", project, "app.agent.list"),
        ("unknown-package", tenant, "app.billing.account.read"),
    ):
        with pytest.raises(OptionalBusinessError) as rejected:
            resolve(package, capability, binding)
        assert rejected.value.code == "runtime_unavailable"
