"""
LiteLLM Client Adapter for Knowledge Graph System

Implements LLMClient interface using LiteLLM library.
Provides unified access to 100+ LLM providers.
"""

import logging
import math
import warnings
from collections.abc import AsyncGenerator, Awaitable, Callable
from contextlib import aclosing
from typing import Any, cast, override

from pydantic import BaseModel

# Suppress Pydantic serialization warnings from litellm's ModelResponse when
# providers inject dynamic fields (e.g. Anthropic's server_tool_use for web search).
# These warnings are harmless -- the field is simply not in the declared schema.
warnings.filterwarnings(
    "ignore",
    message=r"Pydantic serializer warnings",
    category=UserWarning,
)

from src.configuration.config import get_settings
from src.domain.llm_providers.audio_input import (
    OPENAI_AUDIO_INPUT_ADAPTERS,
    declared_audio_input_models,
)
from src.domain.llm_providers.llm_types import (
    LLMClient,
    LLMConfig,
    Message,
    ModelSize,
    RateLimitError,
)
from src.domain.llm_providers.models import ProviderAuthMethod, ProviderConfig
from src.infrastructure.agent.native_computer_use.audio_messages import (
    PreparedAudioInput,
    prepare_audio_input,
)
from src.infrastructure.agent.native_computer_use.store import DeviceBridgeError
from src.infrastructure.llm.completion_finish import (
    ProviderCompletionError,
    check_completion_finish_reason,
)
from src.infrastructure.llm.model_catalog import ModelCatalogService
from src.infrastructure.llm.model_registry import (
    clamp_max_tokens as _clamp_max_tokens,
    get_model_chars_per_token,
    get_model_input_budget,
    get_model_max_input_tokens,
)
from src.infrastructure.llm.param_resolver import resolve_llm_params
from src.infrastructure.llm.provider_credentials import (
    configured_provider_auth_method,
    from_decrypted_api_key,
    resolve_persisted_provider_credential,
)
from src.infrastructure.llm.resilience import (
    get_circuit_breaker_registry,
    get_provider_rate_limiter,
)
from src.infrastructure.plugins.v2.runtime import RuntimeV2Error
from src.infrastructure.security.encryption_service import get_encryption_service

logger = logging.getLogger(__name__)

_ASSISTANT_PAYLOAD_FIELDS = (
    "content",
    "tool_calls",
    "function_call",
    "reasoning_content",
    "reasoning",
    "reasoning_details",
    "thinking_blocks",
    "refusal",
    "audio",
    "annotations",
)


def _sanitize_tool_call_adjacency(messages: list[dict[str, Any]]) -> list[dict[str, Any]]:
    """Drop provider-invalid tool-call/result fragments before LiteLLM sees them.

    Context trimming can remove only part of an assistant/tool-result exchange.
    Anthropic rejects those orphaned tool results before the agent can recover,
    so the final provider boundary must enforce adjacent complete pairs.
    """
    if not messages:
        return []

    sanitized: list[dict[str, Any]] = []
    index = 0
    while index < len(messages):
        message = messages[index]
        role = message.get("role")
        if role == "assistant":
            group, consumed = _sanitize_assistant_tool_group(messages, index)
            sanitized.extend(group)
            index += consumed
            continue
        if role == "tool":
            index += 1
            continue
        sanitized.append(message)
        index += 1
    # Failed/interrupted turns and stripped incomplete tool groups can leave an
    # assistant placeholder with no model-visible payload. Do not invent content
    # for it or send it back as an empty assistant turn on a later retry.
    return [
        message
        for message in sanitized
        if message.get("role") != "assistant"
        or any(message.get(field) for field in _ASSISTANT_PAYLOAD_FIELDS)
    ]


def _sanitize_assistant_tool_group(
    messages: list[dict[str, Any]],
    assistant_index: int,
) -> tuple[list[dict[str, Any]], int]:
    assistant = messages[assistant_index]
    raw_tool_calls = assistant.get("tool_calls")
    if not isinstance(raw_tool_calls, list) or not raw_tool_calls:
        return [assistant], 1

    tool_call_ids = [
        tool_call.get("id")
        for tool_call in raw_tool_calls
        if isinstance(tool_call, dict) and isinstance(tool_call.get("id"), str)
    ]
    if len(tool_call_ids) != len(raw_tool_calls):
        return [_strip_assistant_tool_calls(assistant)], 1

    following_tools: list[dict[str, Any]] = []
    cursor = assistant_index + 1
    while cursor < len(messages) and messages[cursor].get("role") == "tool":
        following_tools.append(messages[cursor])
        cursor += 1

    following_ids = {
        tool_msg.get("tool_call_id")
        for tool_msg in following_tools
        if isinstance(tool_msg.get("tool_call_id"), str)
    }
    if not set(tool_call_ids).issubset(following_ids):
        return [_strip_assistant_tool_calls(assistant)], 1 + len(following_tools)

    kept_ids = set(tool_call_ids)
    return (
        [
            assistant,
            *[tool_msg for tool_msg in following_tools if tool_msg.get("tool_call_id") in kept_ids],
        ],
        1 + len(following_tools),
    )


def _strip_assistant_tool_calls(message: dict[str, Any]) -> dict[str, Any]:
    stripped = {key: value for key, value in message.items() if key != "tool_calls"}
    if stripped.get("content") is None:
        stripped["content"] = ""
    return stripped


# Default API base URLs for known providers
_DEFAULT_API_BASES: dict[str, str] = {
    "deepseek": "https://api.deepseek.com/v1",
    "zai": "https://open.bigmodel.cn/api/paas/v4",
    "kimi": "https://api.moonshot.cn/v1",
    "minimax": "https://api.minimax.io/v1",
    "openrouter": "https://openrouter.ai/api/v1",
    "ollama": "http://localhost:11434",
    "lmstudio": "http://localhost:1234/v1",
    "volcengine": "https://ark.cn-beijing.volces.com/api/v3",
    "xai": "https://api.x.ai/v1",
}

# Provider prefixes for LiteLLM model qualification
_PROVIDER_PREFIXES: dict[str, str] = {
    "anthropic": "anthropic",
    "gemini": "gemini",
    "vertex": "vertex_ai",
    "bedrock": "bedrock",
    "mistral": "mistral",
    "groq": "groq",
    "xai": "xai",
    "deepseek": "deepseek",
    "zai": "zai",
    "minimax": "minimax",
    "openrouter": "openai",
    "kimi": "openai",
    "ollama": "ollama",
    "lmstudio": "openai",
    "dashscope": "dashscope",
    "volcengine": "volcengine",
}


class LiteLLMClient(LLMClient):
    """
    LiteLLM-based implementation of LLMClient.

    Provides unified interface to 100+ LLM providers while maintaining
    compatibility with the expected interface.

    Usage:
        config = LLMConfig(model="qwen-plus", api_key="sk-...")
        provider_config = ProviderConfig(...)
        client = LiteLLMClient(config=config, provider_config=provider_config)
        response = await client.generate_response(messages, response_model=MyModel)
    """

    def __init__(
        self,
        config: LLMConfig,
        provider_config: ProviderConfig,
        cache: bool | None = None,
        catalog: ModelCatalogService | None = None,
    ) -> None:
        """Initialize a client from its runtime configuration and persisted provider."""
        # Use settings default if cache not explicitly provided
        if cache is None:
            settings = get_settings()
            cache = settings.llm_cache_enabled

        super().__init__(config, cache)
        self.provider_config = provider_config
        self._catalog = catalog
        auth = configured_provider_auth_method(
            provider_config.provider_type, provider_config.config
        )

        def decrypt_key(encrypted: str) -> str:
            return get_encryption_service().decrypt(encrypted)

        if auth == ProviderAuthMethod.NONE and not config.api_key:
            self._api_key = resolve_persisted_provider_credential(
                provider_type=provider_config.provider_type,
                config=provider_config.config,
                base_url=provider_config.base_url,
                api_key_encrypted=provider_config.api_key_encrypted,
                decrypt=decrypt_key,
            )
        else:
            self._api_key = from_decrypted_api_key(
                config.api_key or decrypt_key(provider_config.api_key_encrypted)
            )
        self._api_base = self._resolve_api_base()

        # Set LiteLLM environment variable for this provider (fallback)
        self._configure_litellm()

    def _resolve_api_base(self) -> str | None:
        """Resolve the API base URL for this provider."""
        provider_type = self.provider_config.provider_type.value
        default = _DEFAULT_API_BASES.get(provider_type)
        if default:
            return self.provider_config.base_url or default
        if self.provider_config.base_url:
            return self.provider_config.base_url
        return None

    def supports_audio_input(self, model: str) -> bool:
        """Only explicit exact model declarations on an OpenAI-wire adapter enable audio."""
        provider_type = self.provider_config.provider_type.value
        if provider_type not in OPENAI_AUDIO_INPUT_ADAPTERS:
            return False
        adapter_prefix = "volcengine/" if provider_type == "volcengine" else "openai/"
        if "/" in model and not model.startswith(adapter_prefix):
            return False
        return model in {
            self._qualify_model_for_provider(item)
            for item in declared_audio_input_models(self.provider_config.config)
            if item
            in {
                self.provider_config.llm_model,
                self.provider_config.llm_small_model,
                *self.provider_config.secondary_models,
            }
        }

    def _configure_litellm(self) -> None:
        """Configure LiteLLM environment variables as fallback.

        NOTE: Per-request api_key is passed directly in completion_kwargs
        for multi-tenant safety. Env vars remain as fallback only.
        """
        import os

        api_key = self._api_key
        provider_type = self.provider_config.provider_type.value

        # Set env vars as fallback (some LiteLLM codepaths may still check them)
        env_key_map = {
            "openai": "OPENAI_API_KEY",
            "dashscope": "DASHSCOPE_API_KEY",
            "gemini": "GOOGLE_API_KEY",
            "anthropic": "ANTHROPIC_API_KEY",
            "groq": "GROQ_API_KEY",
            "xai": "XAI_API_KEY",
            "mistral": "MISTRAL_API_KEY",
            "deepseek": "DEEPSEEK_API_KEY",
            "zai": "ZAI_API_KEY",
            "kimi": "KIMI_API_KEY",
            "minimax": "MINIMAX_API_KEY",
            "openrouter": "OPENROUTER_API_KEY",
            "volcengine": "VOLCENGINE_API_KEY",
        }
        env_var = env_key_map.get(provider_type)
        if env_var and api_key:
            os.environ[env_var] = api_key
        if provider_type == "gemini" and api_key:
            os.environ["GEMINI_API_KEY"] = api_key

        logger.debug(f"Configured LiteLLM for provider: {provider_type}")

    def _qualify_model_for_provider(self, model: str) -> str:
        """Qualify model with provider prefix when LiteLLM requires it."""
        normalized_model = model.strip()
        if not normalized_model or "/" in normalized_model:
            return normalized_model

        provider_type_raw = str(self.provider_config.provider_type.value or "").strip().lower()
        normalized_provider_type = provider_type_raw
        for suffix in ("_coding", "_embedding", "_reranker"):
            if normalized_provider_type.endswith(suffix):
                normalized_provider_type = normalized_provider_type.removesuffix(suffix)
                break

        prefix = _PROVIDER_PREFIXES.get(normalized_provider_type) or _PROVIDER_PREFIXES.get(
            provider_type_raw
        )
        if prefix:
            return f"{prefix}/{normalized_model}"
        return normalized_model

    def _build_completion_kwargs(  # noqa: C901, PLR0912
        self,
        model: str,
        messages: list[dict[str, Any]],
        max_tokens: int,
        temperature: float | None = None,
        langfuse_context: dict[str, Any] | None = None,
        **extra: Any,
    ) -> dict[str, Any]:
        """Build common completion kwargs for LiteLLM calls.

        Centralizes parameter resolution, api_key, api_base, retries, and
        langfuse metadata -- previously duplicated across 3 methods.

        Parameters are resolved through a multi-layer precedence chain via
        ``resolve_llm_params``:
          1. Explicit per-call overrides (``temperature``, ``**extra``)
          2. Per-tenant provider config (``self.provider_config.config``)
          3. Model metadata defaults (from models.dev snapshot)
          4. Omit (LiteLLM uses its own defaults)
        """
        clamped_max_tokens = _clamp_max_tokens(model, max_tokens)
        normalized_messages = _sanitize_tool_call_adjacency(
            self._normalize_message_contents(
                self._trim_messages_to_input_limit(
                    model=model,
                    messages=messages,
                    max_tokens=clamped_max_tokens,
                )
            )
        )

        # --- Vision capability gating ---
        # Reject image content when the model does not support vision.
        # The error wording includes "Invalid parameter" so that
        # ``_is_client_error()`` classifies it as a client error and
        # the circuit breaker is NOT tripped.
        if self._has_image_content(normalized_messages):
            if self._catalog is not None and not self._catalog.supports_vision(model):
                raise ValueError(
                    f"Invalid parameter: Model '{model}' does not "
                    f"support vision/image inputs. Remove image "
                    f"attachments or select a vision-capable model."
                )

        # Build user-level overrides from explicit params + extra kwargs.
        # ``temperature`` is an explicit arg; anything else (top_p, seed,
        # response_format, ...) arrives via ``**extra``.
        #
        # ``_omit_temperature``: when True, the caller (agent layer) has
        # determined that this model should NOT receive a temperature
        # parameter at all (e.g. certain reasoning models). Without this
        # flag, ``self.temperature`` (typically 0.0) would be injected as
        # a fallback, potentially causing provider-side errors.
        omit_temperature = bool(extra.pop("_omit_temperature", False))
        user_overrides: dict[str, Any] = {}
        if not omit_temperature:
            config_temperature = cast("float | None", self.config.temperature)
            if temperature is not None:
                user_overrides["temperature"] = temperature
            elif config_temperature is not None:
                user_overrides["temperature"] = config_temperature

        # Separate resolver-managed keys from passthrough extras.
        _RESOLVER_KEYS = {
            "temperature",
            "top_p",
            "frequency_penalty",
            "presence_penalty",
            "seed",
            "stop",
            "response_format",
            "max_tokens",
        }
        for key, value in extra.items():
            if key in _RESOLVER_KEYS:
                user_overrides[key] = value

        resolved = resolve_llm_params(
            model,
            user_overrides=user_overrides,
            provider_config=self.provider_config.config,
            catalog=self._catalog,
        )

        # ``max_tokens`` is already clamped by _clamp_max_tokens --
        # do not let the resolver override it.
        resolved.pop("max_tokens", None)

        # Start with model + messages, then layer resolved params and passthrough
        # extras (e.g. ``stream``). If caller requests ``max_completion_tokens``,
        # omit ``max_tokens`` to avoid sending conflicting limits.
        passthrough = {k: v for k, v in extra.items() if k not in _RESOLVER_KEYS}
        max_completion_tokens = passthrough.pop("max_completion_tokens", None)

        kwargs: dict[str, Any] = {
            "model": model,
            "messages": normalized_messages,
            **resolved,
            **passthrough,
        }
        if isinstance(max_completion_tokens, int) and max_completion_tokens > 0:
            kwargs["max_completion_tokens"] = _clamp_max_tokens(model, max_completion_tokens)
        else:
            kwargs["max_tokens"] = clamped_max_tokens
        if self._api_key:
            kwargs["api_key"] = self._api_key
        if self._api_base:
            kwargs["api_base"] = self._api_base

        if langfuse_context:
            trace_id = langfuse_context.get("trace_id")
            session_id = langfuse_context.get("session_id") or langfuse_context.get(
                "conversation_id"
            )
            langfuse_metadata = {
                "generation_name": langfuse_context.get("generation_name")
                or langfuse_context.get("trace_name", "llm_call"),
                "trace_id": trace_id,
                "session_id": session_id,
                "trace_user_id": langfuse_context.get("user_id"),
                "tags": langfuse_context.get("tags", []),
            }
            if langfuse_context.get("extra"):
                langfuse_metadata.update(langfuse_context["extra"])
            kwargs["metadata"] = {
                key: value for key, value in langfuse_metadata.items() if value is not None
            }

        settings = get_settings()
        if any(
            isinstance(message.get("content"), list)
            and any(
                isinstance(part, dict) and part.get("type") == "input_audio"
                for part in message["content"]
            )
            for message in normalized_messages
        ):
            kwargs["metadata"] = {**kwargs.get("metadata", {}), "mask_input": True}
        kwargs["num_retries"] = settings.llm_max_retries
        return kwargs

    @staticmethod
    def _estimate_input_tokens(model: str, messages: list[dict[str, Any]]) -> int | None:
        """Estimate input tokens using LiteLLM tokenizer for provider-aware counting."""
        import litellm

        # Audio has its own byte/count budget and provider tokenizer. Base64 is
        # transport encoding, not text context; never send it to a text tokenizer.
        text_messages = []
        for message in messages:
            content = message.get("content")
            if isinstance(content, list):
                content = [
                    {"type": "text", "text": "[audio input]"}
                    if isinstance(part, dict) and part.get("type") == "input_audio"
                    else part
                    for part in content
                ]
            text_messages.append({**message, "content": content})
        try:
            return int(litellm.token_counter(model=model, messages=text_messages))
        except Exception as e:
            logger.debug(f"Failed to estimate prompt tokens for {model}: {e}")
            return None

    @staticmethod
    def _estimate_message_chars(messages: list[dict[str, Any]]) -> int:
        """Estimate message size in characters for conservative fallback budgeting.

        For multimodal content arrays, text parts are measured by length and
        image_url parts are assigned a fixed character budget (~85 tokens).
        """
        # Approximate character cost per image (mirrors window_manager convention
        # of ~85 tokens per image at ~4 chars/token).
        _IMAGE_CHAR_BUDGET = 340

        total_chars = 0
        for msg in messages:
            total_chars += len(str(msg.get("role", "")))
            total_chars += len(str(msg.get("name", "")))
            total_chars += len(str(msg.get("tool_call_id", "")))
            content = msg.get("content", "")
            if isinstance(content, str):
                total_chars += len(content)
            elif isinstance(content, list):
                # Multimodal content array (OpenAI format)
                for part in content:
                    if isinstance(part, dict):
                        part_type = part.get("type", "")
                        if part_type == "text":
                            total_chars += len(str(part.get("text", "")))
                        elif part_type == "image_url":
                            total_chars += _IMAGE_CHAR_BUDGET
                        elif part_type == "input_audio":
                            total_chars += len("[audio input]")
                        else:
                            total_chars += len(str(part))
                    else:
                        total_chars += len(str(part))
            else:
                total_chars += len(str(content))
            tool_calls = msg.get("tool_calls")
            if tool_calls is not None:
                total_chars += len(str(tool_calls))
        return total_chars

    @staticmethod
    def _has_image_content(messages: list[dict[str, Any]]) -> bool:
        """Check if any message contains ``image_url`` content parts.

        Scans the multimodal content arrays (OpenAI format) for image
        parts.  Text-only messages and plain string content are ignored.
        """
        for msg in messages:
            content = msg.get("content")
            if isinstance(content, list):
                for part in content:
                    if isinstance(part, dict) and part.get("type") == "image_url":
                        return True
        return False

    def _estimate_effective_input_tokens(self, model: str, messages: list[dict[str, Any]]) -> int:
        """Estimate effective input tokens using tokenizer + char-based guard."""
        token_count = self._estimate_input_tokens(model, messages)
        chars = self._estimate_message_chars(messages)
        chars_per_token = max(0.1, get_model_chars_per_token(model))
        char_estimate = math.ceil(chars / chars_per_token)
        if token_count is None:
            return char_estimate
        return max(token_count, char_estimate)

    @staticmethod
    def _truncate_text_middle(text: str, max_chars: int) -> str:
        """Truncate text while preserving both head and tail context."""
        if max_chars <= 0:
            return ""
        if len(text) <= max_chars:
            return text
        marker = "\n...[truncated]...\n"
        if max_chars <= len(marker) + 20:
            return text[-max_chars:]
        head = (max_chars - len(marker)) // 2
        tail = max_chars - len(marker) - head
        return f"{text[:head]}{marker}{text[-tail:]}"

    def _truncate_largest_message(
        self,
        messages: list[dict[str, Any]],
        target_tokens: int,
        current_tokens: int,
        prefer_non_system: bool,
    ) -> bool:
        """Truncate the largest string content message in-place."""
        candidates = [
            idx
            for idx, msg in enumerate(messages)
            if isinstance(msg.get("content"), str) and msg.get("content")
        ]
        if not candidates:
            return False
        if prefer_non_system:
            non_system = [idx for idx in candidates if messages[idx].get("role") != "system"]
            if non_system:
                candidates = non_system
        target_idx = max(candidates, key=lambda idx: len(str(messages[idx].get("content", ""))))
        original = str(messages[target_idx]["content"])
        if not original:
            return False
        shrink_ratio = min(0.95, max(0.05, target_tokens / max(1, current_tokens)))
        next_chars = max(128, int(len(original) * shrink_ratio))
        if next_chars >= len(original):
            next_chars = max(1, len(original) - max(32, len(original) // 10))
        messages[target_idx]["content"] = self._truncate_text_middle(original, next_chars)
        return True

    def _truncate_largest_messages_until_within_budget(
        self,
        model: str,
        messages: list[dict[str, Any]],
        input_limit: int,
        token_count: int,
    ) -> int:
        """Shrink large message bodies while preserving conversation structure."""
        for _ in range(8):
            if token_count <= input_limit:
                break
            updated = self._truncate_largest_message(
                messages=messages,
                target_tokens=input_limit,
                current_tokens=token_count,
                prefer_non_system=True,
            )
            if not updated:
                break
            token_count = self._estimate_effective_input_tokens(model, messages)
        return token_count

    @staticmethod
    def _oldest_trimmable_message_index(
        messages: list[dict[str, Any]],
        keep_system_prompt: bool,
    ) -> int | None:
        """Find the oldest message that can be dropped without losing the user anchor."""
        protected_indexes: set[int] = set()
        if keep_system_prompt and messages:
            protected_indexes.add(0)

        for idx in range(len(messages) - 1, -1, -1):
            if messages[idx].get("role") == "user":
                protected_indexes.add(idx)
                break

        for idx in range(len(messages)):
            if idx not in protected_indexes:
                return idx
        return None

    def _trim_messages_to_input_limit(
        self,
        model: str,
        messages: list[dict[str, Any]],
        max_tokens: int,
    ) -> list[dict[str, Any]]:
        """Trim oldest context when estimated input tokens exceed model input budget."""
        hard_input_limit = get_model_max_input_tokens(model, max_tokens)
        input_limit = get_model_input_budget(model, max_tokens)
        token_count = self._estimate_effective_input_tokens(model, messages)
        if token_count <= input_limit:
            return messages

        original_count = token_count
        trimmed = [dict(msg) for msg in messages]
        keep_system_prompt = bool(trimmed and trimmed[0].get("role") == "system")
        min_messages = 2 if keep_system_prompt else 1

        while token_count > input_limit and len(trimmed) > min_messages:
            drop_index = self._oldest_trimmable_message_index(
                messages=trimmed,
                keep_system_prompt=keep_system_prompt,
            )
            if drop_index is None:
                break
            del trimmed[drop_index]
            token_count = self._estimate_effective_input_tokens(model, trimmed)

        token_count = self._truncate_largest_messages_until_within_budget(
            model=model,
            messages=trimmed,
            input_limit=input_limit,
            token_count=token_count,
        )

        # Last resort: try to trim system prompt content before deleting it.
        if token_count > input_limit and keep_system_prompt and len(trimmed) > 1:
            system_content = trimmed[0].get("content", "")
            has_mandatory_skill = "<mandatory-skill" in str(system_content)

            if has_mandatory_skill:
                # Preserve mandatory-skill block, trim other sections
                trimmed[0] = dict(trimmed[0])
                trimmed[0]["content"] = self._trim_system_prompt_preserve_skill(str(system_content))
                token_count = self._estimate_effective_input_tokens(model, trimmed)
                if token_count <= input_limit:
                    logger.info("Trimmed system prompt while preserving mandatory-skill block")

            # Only delete system message if still over limit AND no mandatory skill
            if token_count > input_limit:
                if has_mandatory_skill:
                    logger.warning(
                        "System prompt with mandatory-skill still exceeds limit after trimming. "
                        "Keeping it to preserve skill instructions."
                    )
                else:
                    del trimmed[0]
                    token_count = self._estimate_effective_input_tokens(model, trimmed)

        # Final fallback: truncate largest remaining content until within budget.
        token_count = self._truncate_largest_messages_until_within_budget(
            model=model,
            messages=trimmed,
            input_limit=input_limit,
            token_count=token_count,
        )

        if token_count > input_limit:
            logger.warning(
                "Prompt still exceeds input budget after trimming: "
                f"model={model}, tokens={token_count}, budget={input_limit}, hard_limit={hard_input_limit}"
            )
            return trimmed

        logger.info(
            "Trimmed prompt to input budget: "
            f"model={model}, tokens={original_count}->{token_count}, "
            f"budget={input_limit}, hard_limit={hard_input_limit}, "
            f"messages={len(messages)}->{len(trimmed)}"
        )
        return trimmed

    @staticmethod
    def _trim_system_prompt_preserve_skill(content: str) -> str:
        """Trim system prompt content while preserving <mandatory-skill> blocks.

        Removes sections that are least critical when a forced skill is active:
        - Workspace guidelines
        - SubAgent descriptions
        - Mode reminders

        Preserves:
        - <mandatory-skill> block (highest priority)
        - Environment context (needed for tool execution)
        - Tool descriptions (needed for skill's tools)
        """
        import re

        # Extract mandatory-skill block
        skill_match = re.search(
            r"(<mandatory-skill.*?</mandatory-skill>)",
            content,
            re.DOTALL,
        )
        if not skill_match:
            return content

        skill_block = skill_match.group(1)

        # Remove low-priority sections
        trimmed = content
        # Remove subagent section
        trimmed = re.sub(
            r"## Available SubAgents.*?(?=\n## |\n<|\Z)",
            "",
            trimmed,
            flags=re.DOTALL,
        )
        # Remove workspace section
        trimmed = re.sub(
            r"## Workspace Guidelines.*?(?=\n## |\n<|\Z)",
            "",
            trimmed,
            flags=re.DOTALL,
        )

        # Ensure skill block is still present
        if "<mandatory-skill" not in trimmed:
            trimmed = skill_block + "\n\n" + trimmed

        return trimmed.strip()

    @staticmethod
    def _is_client_error(e: Exception) -> bool:
        """Check if an exception is a client-side error (400-level).

        Client errors (invalid params, input too long, etc.) should NOT trip
        the circuit breaker because the provider is healthy — the request
        was simply invalid.
        """
        error_str = str(e).lower()
        if LiteLLMClient._is_provider_protocol_error(error_str):
            return False
        client_indicators = [
            "invalidparameter",
            "invalid_parameter",
            "invalid parameter",
            "bad request",
            "400",
            "invalid_request_error",
            "context_length_exceeded",
            "content_policy_violation",
        ]
        return any(indicator in error_str for indicator in client_indicators)

    @staticmethod
    def _is_provider_protocol_error(error_str: str) -> bool:
        """Return True for provider transport/protocol failures wrapped as 400s."""
        protocol_markers = (
            "expected http/, rtsp/ or ice/",
            "anthropicexception - 400",
        )
        return all(marker in error_str for marker in protocol_markers)

    async def _execute_with_resilience(
        self,
        coro_factory: Callable[[], Awaitable[Any]],
        *,
        audio: PreparedAudioInput | None = None,
    ) -> None:
        """Execute an LLM call with circuit breaker and rate limiter.

        Args:
            coro_factory: A callable that returns an awaitable (the LiteLLM call).

        Returns:
            The response from LiteLLM.
        """
        rate_limiter = get_provider_rate_limiter()
        circuit_breaker_registry = get_circuit_breaker_registry()
        provider_type = self.provider_config.provider_type
        circuit_breaker = circuit_breaker_registry.get(provider_type)

        if not circuit_breaker.can_execute():
            raise RateLimitError(
                f"Circuit breaker open for {provider_type.value}, "
                f"provider is temporarily unavailable"
            )

        try:
            async with (audio or PreparedAudioInput([])).admission(
                lambda: rate_limiter.acquire(provider_type)
            ):
                result = await coro_factory()
            circuit_breaker.record_success()
            return result
        except (RuntimeV2Error, DeviceBridgeError):
            raise
        except Exception as e:
            if not self._is_client_error(e):
                circuit_breaker.record_failure()
            error_message = str(e).lower()
            if any(
                kw in error_message
                for kw in ["rate limit", "quota", "throttling", "request denied", "429"]
            ):
                raise RateLimitError(f"Rate limit error: {e}") from e
            raise

    @staticmethod
    def _normalize_message_content(content: Any) -> Any:
        """Normalize nullable message content before provider submission."""
        if content is None:
            return ""
        return content

    @staticmethod
    def _normalize_message_contents(messages: list[dict[str, Any]]) -> list[dict[str, Any]]:
        """Return message copies with provider-valid content values."""
        normalized: list[dict[str, Any]] = []
        for message in messages:
            message_copy = dict(message)
            message_copy["content"] = LiteLLMClient._normalize_message_content(
                message_copy.get("content", "")
            )
            normalized.append(message_copy)
        return normalized

    @staticmethod
    def _convert_message(m: Any) -> dict[str, Any]:
        """Convert a message to LiteLLM dict format, preserving tool-related fields.

        Handles both dict messages and Message objects. Preserves:
        - tool_calls (on assistant messages, required by Anthropic)
        - tool_call_id (on tool result messages, required by Anthropic)
        - name (on tool result messages)
        """
        if isinstance(m, dict):
            msg: dict[str, Any] = {
                "role": m.get("role", "user"),
                "content": LiteLLMClient._normalize_message_content(m.get("content", "")),
            }
            for field in (*_ASSISTANT_PAYLOAD_FIELDS[1:], "tool_call_id", "name", "cache_control"):
                if field in m:
                    msg[field] = m[field]
            return msg
        return {"role": m.role, "content": LiteLLMClient._normalize_message_content(m.content)}

    @override
    async def generate(
        self,
        messages: list[Message] | list[dict[str, Any]],
        tools: list[dict[str, Any]] | None = None,
        temperature: float | None = None,
        max_tokens: int = 4096,
        model_size: ModelSize = ModelSize.medium,
        langfuse_context: dict[str, Any] | None = None,
        **kwargs: Any,
    ) -> dict[str, Any]:
        """
        Generate a non-streaming response with optional tool calling support.

        Args:
            messages: List of messages (dicts or Message objects)
            tools: Optional tool definitions for function calling
            temperature: Sampling temperature (defaults to client temperature)
            max_tokens: Maximum tokens to generate
            model_size: Which model to use (small or medium)
            langfuse_context: Optional context for Langfuse tracing
            **kwargs: Additional LiteLLM parameters

        Returns:
            Dict with content, tool_calls, and finish_reason
        """
        import litellm

        def _get_attr(obj: Any, key: str, default: Any = None) -> Any:
            if isinstance(obj, dict):
                return obj.get(key, default)
            return getattr(obj, key, default)

        litellm_messages = [self._convert_message(m) for m in messages]
        model = self._get_model_for_size(model_size)
        model_override = kwargs.pop("model", None)
        if isinstance(model_override, str) and model_override.strip():
            model = self._qualify_model_for_provider(model_override)
        effective_temp = self.temperature if temperature is None else temperature
        audio = await prepare_audio_input(
            litellm_messages,
            supported=self.supports_audio_input(model),
            provider=self.provider_config,
        )
        litellm_messages = audio.messages

        # Check response cache (only for non-tool, deterministic calls)
        if self.cache and not tools and effective_temp == 0 and not audio.references:
            from src.infrastructure.llm.cache import get_response_cache

            cache = get_response_cache()
            cached = await cache.get(litellm_messages, model=model, temperature=effective_temp)
            if cached is not None:
                check_completion_finish_reason(cached.get("finish_reason"))
                return cached

        completion_kwargs = self._build_completion_kwargs(
            model=model,
            messages=litellm_messages,
            max_tokens=max_tokens,
            temperature=temperature,
            langfuse_context=langfuse_context,
            stream=False,
            **kwargs,
        )
        if tools:
            completion_kwargs["tools"] = tools

        response = await self._execute_with_resilience(
            lambda: audio.complete(litellm.acompletion, completion_kwargs),
            audio=audio,
        )

        if response is None:
            raise ValueError("LLM response is None")

        if not response.choices:
            raise ValueError("No choices in response")

        choice = response.choices[0]
        finish_reason = _get_attr(choice, "finish_reason", None)
        check_completion_finish_reason(finish_reason)
        message = _get_attr(choice, "message", {})

        content = _get_attr(message, "content", "") or ""
        tool_calls = _get_attr(message, "tool_calls", None)
        # LiteLLM returns Pydantic calls; the public generate contract is JSON.
        tool_calls = [
            call.model_dump(mode="json") if isinstance(call, BaseModel) else call
            for call in (tool_calls or [])
        ]
        result = {
            "content": content,
            "tool_calls": tool_calls or [],
            "finish_reason": finish_reason,
        }

        # Include usage data for cost tracking
        if hasattr(response, "usage") and response.usage:
            usage = response.usage
            result["usage"] = {
                "input_tokens": getattr(usage, "prompt_tokens", 0) or 0,
                "output_tokens": getattr(usage, "completion_tokens", 0) or 0,
                "total_tokens": getattr(usage, "total_tokens", 0) or 0,
            }

        # Store in cache (only for non-tool, deterministic calls)
        if self.cache and not tools and effective_temp == 0 and not audio.references:
            from src.infrastructure.llm.cache import get_response_cache

            cache = get_response_cache()
            await cache.set(litellm_messages, result, model=model, temperature=effective_temp)

        return result

    @override
    async def generate_stream(
        self,
        messages: list[Message],
        max_tokens: int = 4096,
        model_size: ModelSize = ModelSize.medium,
        langfuse_context: dict[str, Any] | None = None,
        **kwargs: Any,
    ) -> AsyncGenerator[Any, None]:
        """
        Generate streaming response using LiteLLM.

        Args:
            messages: List of messages (system, user, assistant)
            max_tokens: Maximum tokens in response
            model_size: Which model to use (small or medium)
            langfuse_context: Optional context for Langfuse tracing
            **kwargs: Additional arguments for litellm

        Yields:
            Response chunks
        """
        import litellm

        request_recorder = kwargs.pop("_request_recorder_v2", None)
        model = self._get_model_for_size(model_size)
        model_override = kwargs.pop("model", None)
        if isinstance(model_override, str) and model_override.strip():
            model = self._qualify_model_for_provider(model_override)
        litellm_messages = [self._convert_message(m) for m in messages]

        audio = await prepare_audio_input(
            litellm_messages,
            supported=self.supports_audio_input(model),
            provider=self.provider_config,
        )
        litellm_messages = audio.messages

        completion_kwargs = self._build_completion_kwargs(
            model=model,
            messages=litellm_messages,
            max_tokens=max_tokens,
            langfuse_context=langfuse_context,
            stream=True,
            **kwargs,
        )

        from src.infrastructure.llm.project_chat_stream_adapter import adapt_project_chat_request

        adapter = await adapt_project_chat_request(self.provider_config, completion_kwargs)
        rate_limiter = get_provider_rate_limiter()
        circuit_breaker_registry = get_circuit_breaker_registry()
        provider_type = self.provider_config.provider_type
        circuit_breaker = circuit_breaker_registry.get(provider_type)

        if not circuit_breaker.can_execute():
            raise RateLimitError(
                f"Circuit breaker open for {provider_type.value}, "
                f"provider is temporarily unavailable"
            )

        try:
            async with audio.admission(lambda: rate_limiter.acquire(provider_type)):
                if adapter:
                    await adapter.authority.authorize()
                from src.infrastructure.plugins.v2.model_request_log import (
                    recorded_completion_stream_v2,
                )

                source = recorded_completion_stream_v2(
                    litellm.acompletion,
                    completion_kwargs,
                    request_recorder,
                    owned_transport=bool(audio.references) or adapter is not None,
                )
                async with aclosing(source):
                    async for chunk in audio.stream(source):
                        if adapter:
                            await adapter.authority.authorize()
                            adapter.filter_chunk(chunk)
                        choices = getattr(chunk, "choices", None)
                        if choices:
                            check_completion_finish_reason(
                                getattr(choices[0], "finish_reason", None)
                            )
                        yield chunk
            circuit_breaker.record_success()
        except (RuntimeV2Error, DeviceBridgeError, ProviderCompletionError):
            raise
        except Exception as e:
            if not self._is_client_error(e):
                circuit_breaker.record_failure()
            error_message = str(e).lower()
            if any(
                kw in error_message
                for kw in ["rate limit", "quota", "throttling", "request denied", "429"]
            ):
                raise RateLimitError(f"Rate limit error: {e}") from e
            logger.error("LiteLLM streaming error error_type=%s", type(e).__name__)
            raise

    @override
    async def _generate_response(
        self,
        messages: list[Message],
        response_model: type[BaseModel] | None = None,
        max_tokens: int = 4096,
        model_size: ModelSize = ModelSize.medium,
        langfuse_context: dict[str, Any] | None = None,
    ) -> dict[str, Any]:
        """
        Generate response using LiteLLM with optional structured output.

        Args:
            messages: List of messages (system, user, assistant)
            response_model: Optional Pydantic model for structured output
            max_tokens: Maximum tokens in response
            model_size: Which model to use (small or medium)
            langfuse_context: Optional context for Langfuse tracing

        Returns:
            Dictionary with response content or parsed structured data

        Raises:
            RateLimitError: If provider rate limit is hit
            Exception: For other errors
        """
        import litellm

        model = self._get_model_for_size(model_size)
        litellm_messages = [self._convert_message(m) for m in messages]
        audio = await prepare_audio_input(
            litellm_messages,
            supported=self.supports_audio_input(model),
            provider=self.provider_config,
        )
        litellm_messages = audio.messages

        completion_kwargs = self._build_completion_kwargs(
            model=model,
            messages=litellm_messages,
            max_tokens=max_tokens,
            langfuse_context=langfuse_context,
        )

        # Add structured output if requested
        if response_model:
            schema = response_model.model_json_schema()
            litellm_messages[0]["content"] += (
                f"\n\nRespond with a JSON object in the following format:\n\n{schema}"
            )
            try:
                completion_kwargs["response_format"] = {"type": "json_object"}
            except Exception as e:
                logger.debug(f"response_format not supported: {e}")

        try:
            response = await self._execute_with_resilience(
                lambda: audio.complete(litellm.acompletion, completion_kwargs),
                audio=audio,
            )

            if response is None:
                raise ValueError("LLM response is None")

            if not response.choices:
                raise ValueError("No choices in response")

            choice = response.choices[0]
            check_completion_finish_reason(getattr(choice, "finish_reason", None))
            content = choice.message["content"]

            if response_model:
                try:
                    import json

                    content = content.strip()
                    if content.startswith("```json"):
                        content = content[7:]
                    elif content.startswith("```"):
                        content = content[3:]
                    if content.endswith("```"):
                        content = content[:-3]
                    content = content.strip()

                    parsed_data = json.loads(content)
                    validated = response_model.model_validate(parsed_data)
                    return validated.model_dump()
                except Exception as e:
                    logger.error(
                        "Failed to parse/validate JSON response error_type=%s content_length=%s",
                        type(e).__name__,
                        len(content) if isinstance(content, str) else 0,
                    )
                    raise ValueError("Structured output parse/validation failed") from e

            return {"content": content}

        except RateLimitError:
            raise
        except Exception as e:
            logger.error("LiteLLM error error_type=%s", type(e).__name__)
            raise

    def _get_model_for_size(self, model_size: ModelSize) -> str:
        """
        Get appropriate model name for requested size.

        Args:
            model_size: Small or medium

        Returns:
            Model name
        """
        model = self.provider_config.llm_model
        if model_size == ModelSize.small:
            model = self.provider_config.llm_small_model or self.provider_config.llm_model

        if model is None:
            raise ValueError("LLM model is not configured for provider")

        return self._qualify_model_for_provider(model)

    def _get_provider_type(self) -> str:
        """
        Return provider type for observability.

        Returns:
            Provider type string (e.g., "litellm-openai")
        """
        return f"litellm-{self.provider_config.provider_type.value}"


def create_litellm_client(
    provider_config: ProviderConfig,
    cache: bool | None = None,
    catalog: ModelCatalogService | None = None,
) -> LiteLLMClient:
    """
    Factory function to create LiteLLM client from provider configuration.

    Args:
        provider_config: Provider configuration
        cache: Enable response caching (defaults to LLM_CACHE_ENABLED setting)
        catalog: Optional model catalog for parameter defaults resolution

    Returns:
        Configured LiteLLMClient instance
    """
    if provider_config.llm_model is None:
        raise ValueError("LLM model is not configured for provider")

    config = LLMConfig(
        model=provider_config.llm_model,
        small_model=provider_config.llm_small_model,
        temperature=0,
        max_tokens=4096,
    )

    return LiteLLMClient(
        config=config,
        provider_config=provider_config,
        cache=cache,
        catalog=catalog,
    )
