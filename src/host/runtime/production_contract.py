"""Contracts the production signed-page path actually shares.

The kernel checks the in-process half at boot. The cross-client test reads the
same constants from the web and desktop sources. Renderer V2 is not this path.
"""

from __future__ import annotations

PRODUCTION_SURFACE = "signed-page"
HOST_ABI = (2, 1, 0)
GUEST_COMMANDS_PER_SCOPE = 16
PAGE_INFLIGHT_REQUESTS = 16
PAGE_COMMAND_PAYLOAD_BYTES = 65536
PAGE_CONNECT_SRC = "none"
RENDERER_V2_IS_PRODUCTION = False


def assert_backend_contract() -> None:
    """Fail closed when the host ABI or guest cap drifts from this contract."""
    from memstack_plugin_sdk import compatibility as host_compatibility

    from src.host.runtime.guest_commands import GUEST_COMMANDS_PER_USER_PROJECT

    if (
        host_compatibility.HOST_ABI != HOST_ABI
        or RENDERER_V2_IS_PRODUCTION
        or PRODUCTION_SURFACE != "signed-page"
    ):
        raise RuntimeError("host ABI drifted from the production plugin contract")
    if GUEST_COMMANDS_PER_USER_PROJECT != GUEST_COMMANDS_PER_SCOPE:
        raise RuntimeError("guest command cap drifted from the production plugin contract")


def require_kernel_application_runtime(settings: object) -> None:
    """A production kernel does not start without the application runtime."""
    if getattr(settings, "environment", None) != "production":
        return
    if not getattr(settings, "package_application_runtime_url", None):
        raise RuntimeError(
            "PACKAGE_APPLICATION_RUNTIME_URL is required before the package kernel starts"
        )
