"""The package kernel executes signed commands on the application runtime."""

from __future__ import annotations

from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError


def configured_application_runtime(request: object) -> str | None:
    """Return the application runtime origin, or None when this process may run guests.

    The kernel does not treat an in-process package context as that runtime. A missing
    origin there is an explicit unavailable runtime, including when the image has no
    plugin tree to import.
    """
    state = getattr(getattr(request, "app", None), "state", None)
    origin = getattr(state, "package_application_runtime_origin", None)
    if isinstance(origin, str) and origin:
        return origin
    kernel = bool(getattr(state, "package_kernel_requires_application_runtime", False))
    from src.host.operations.guest_lookup import in_process_guest_available

    if kernel or not in_process_guest_available():
        raise OptionalBusinessError("runtime_unavailable", "application runtime is not configured")
    return None
