"""Command document failures use the same client status as other invalid input."""

import pytest

from src.infrastructure.adapters.primary.web.routers.optional_business_http_v2 import _http
from src.infrastructure.plugins.v2.signed_optional_business_v2 import OptionalBusinessError

pytestmark = pytest.mark.unit


def test_input_schema_failures_are_unprocessable() -> None:
    denied = _http(OptionalBusinessError("input_schema", "title is too long"))
    invalid = _http(OptionalBusinessError("invalid_input", "command value must be an object"))
    forbidden = _http(OptionalBusinessError("forbidden", "command is unavailable"))
    assert denied.status_code == 422
    assert invalid.status_code == 422
    assert forbidden.status_code == 403


def test_output_schema_failures_are_server_errors() -> None:
    denied = _http(OptionalBusinessError("output_schema", "command returned an unexpected field"))
    assert 500 <= denied.status_code < 600
    assert denied.status_code != 422
