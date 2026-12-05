"""Bind business guest services into the host without the host importing them."""

from __future__ import annotations

import json
from importlib.resources import files
from typing import Any

from plugins.business.agent.guest import attachments
from plugins.business.guest_runtime import host_capabilities, host_data, host_loopback
from src.host.operations.guest_binding import GuestBinding, bind_guest_runtime
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError


def _agent_channel_document() -> dict[str, Any]:
    payload = files("plugins.business.agent.guest").joinpath("channels.json").read_text()
    document = json.loads(payload)
    if not isinstance(document, dict):
        raise OptionalBusinessError("invalid_package", "agent channel declaration is invalid")
    return document


def bind_host() -> None:
    bind_guest_runtime(
        GuestBinding(
            capabilities=host_capabilities.CAPABILITIES,
            data_plane=host_data,
            loopback=host_loopback,
            attachments=attachments,
            agent_channel_document=_agent_channel_document,
        )
    )
