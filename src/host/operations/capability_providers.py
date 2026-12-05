"""Read-only capability inputs that the deployment offers to signed guest commands."""

from collections.abc import Callable, Mapping
from types import MappingProxyType
from typing import TYPE_CHECKING, Any

if TYPE_CHECKING:
    from src.infrastructure.plugins.v2.signed_optional_business_v2 import TenantBindingV2

SCOPE_READ = "app.host.scope.read"


def _read_scope(scope: "TenantBindingV2") -> dict[str, Any]:
    return {
        "tenant_id": scope.tenant_id,
        "project_id": getattr(scope, "project_id", None),
    }


type CapabilityProvider = Callable[["TenantBindingV2"], dict[str, Any]]
PROVIDERS: Mapping[str, CapabilityProvider] = MappingProxyType({SCOPE_READ: _read_scope})
