"""Pooled LiteLLM clients follow the canonical persisted provider auth policy."""

from datetime import UTC, datetime
from unittest.mock import Mock
from uuid import uuid4

import pytest

from src.domain.llm_providers.models import (
    ProviderConfig,
    ProviderType,
    UnsupportedProviderAuthError,
)
from src.infrastructure.llm.litellm import litellm_client

pytestmark = pytest.mark.unit


def provider(provider_type: ProviderType, auth_method: str, **config: str) -> ProviderConfig:
    return ProviderConfig(
        id=uuid4(),
        name="synthetic provider",
        provider_type=provider_type,
        api_key_encrypted="ciphertext-created-in-another-process",
        llm_model="model",
        config={"auth_method": auth_method, **config},
        created_at=datetime.now(UTC),
        updated_at=datetime.now(UTC),
    )


def test_pooled_local_no_auth_never_decrypts_a_placeholder(monkeypatch: pytest.MonkeyPatch) -> None:
    key_service = Mock(side_effect=AssertionError("no-auth must not request the encryption key"))
    monkeypatch.setattr(litellm_client, "get_encryption_service", key_service)
    client = litellm_client.create_litellm_client(
        provider(ProviderType.OLLAMA, "none"), cache=False
    )
    assert client._api_key is None
    key_service.assert_not_called()


def test_pooled_no_auth_is_not_allowed_for_remote_providers(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    key_service = Mock(side_effect=AssertionError("invalid no-auth must not decrypt"))
    monkeypatch.setattr(litellm_client, "get_encryption_service", key_service)
    with pytest.raises(UnsupportedProviderAuthError, match="not supported"):
        litellm_client.create_litellm_client(provider(ProviderType.OPENAI, "none"), cache=False)
    key_service.assert_not_called()


def test_pooled_stored_api_key_is_decrypted_once(monkeypatch: pytest.MonkeyPatch) -> None:
    monkeypatch.delenv("OPENAI_API_KEY", raising=False)
    key_service = Mock()
    key_service.decrypt.return_value = "synthetic-credential"
    monkeypatch.setattr(litellm_client, "get_encryption_service", lambda: key_service)
    config = provider(ProviderType.OPENAI, "api_key")
    client = litellm_client.create_litellm_client(config, cache=False)
    assert client._api_key == "synthetic-credential"
    key_service.decrypt.assert_called_once_with(config.api_key_encrypted)
