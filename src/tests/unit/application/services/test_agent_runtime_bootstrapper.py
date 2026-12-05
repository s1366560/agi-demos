"""Unit tests for AgentRuntimeBootstrapper runtime mode behavior."""

import asyncio
import signal
from types import ModuleType, SimpleNamespace
from unittest.mock import AsyncMock, MagicMock, patch

import pytest

from src.application.services.agent.runtime_bootstrapper import (
    AgentRuntimeBootstrapper,
    _merge_workspace_context_from_conversation,
    _workspace_context_from_conversation,
)
from src.domain.llm_providers.models import ProviderCredentialRequiredError, ProviderType
from src.domain.model.agent.tenant_agent_config import TenantAgentConfig
from src.infrastructure.agent.actor.types import ProjectAgentActorConfig, ProjectChatRequest
from src.infrastructure.llm.provider_credentials import NO_API_KEY_SENTINEL


@pytest.fixture(autouse=True)
def _reset_local_task_tracking() -> None:
    AgentRuntimeBootstrapper._local_chat_tasks.clear()
    AgentRuntimeBootstrapper._local_chat_abort_signals.clear()
    AgentRuntimeBootstrapper._local_chat_queues.clear()
    AgentRuntimeBootstrapper._local_chat_queue_tasks.clear()
    AgentRuntimeBootstrapper._local_subprocesses.clear()
    AgentRuntimeBootstrapper._local_subprocess_request_paths.clear()
    AgentRuntimeBootstrapper._local_subprocess_superseded.clear()
    with patch(
        "src.application.services.agent.runtime_bootstrapper._current_plugin_distribution_v2",
        return_value=(None, None),
    ):
        yield
    AgentRuntimeBootstrapper._local_chat_tasks.clear()
    AgentRuntimeBootstrapper._local_chat_abort_signals.clear()
    AgentRuntimeBootstrapper._local_chat_queues.clear()
    AgentRuntimeBootstrapper._local_chat_queue_tasks.clear()
    AgentRuntimeBootstrapper._local_subprocesses.clear()
    AgentRuntimeBootstrapper._local_subprocess_request_paths.clear()
    AgentRuntimeBootstrapper._local_subprocess_superseded.clear()


class _FakeTask:
    def __init__(self, done: bool = False) -> None:
        self._done = done
        self.cancel_called = False
        self.callbacks = []

    def done(self) -> bool:
        return self._done

    def cancel(self) -> None:
        self.cancel_called = True
        self._done = True

    def add_done_callback(self, callback) -> None:
        self.callbacks.append(callback)


class _FakeProcess:
    def __init__(self, *, pid: int, returncode: int | None = None) -> None:
        self.pid = pid
        self.returncode = returncode
        self.terminate_called = False
        self.kill_called = False

    def terminate(self) -> None:
        self.terminate_called = True
        self.returncode = -15

    def kill(self) -> None:
        self.kill_called = True
        self.returncode = -9

    async def wait(self) -> int:
        return self.returncode if self.returncode is not None else 0


@pytest.fixture
def bootstrapper() -> AgentRuntimeBootstrapper:
    """Create bootstrapper instance."""
    return AgentRuntimeBootstrapper()


@pytest.fixture
def conversation() -> SimpleNamespace:
    """Create minimal conversation object for runtime bootstrapper tests."""
    return SimpleNamespace(
        id="conv-1",
        tenant_id="tenant-1",
        project_id="proj-1",
        user_id="user-1",
        is_in_plan_mode=False,
        agent_config={"selected_agent_id": "builtin:all-access"},
    )


@pytest.fixture
def tenant_agent_config(conversation: SimpleNamespace) -> TenantAgentConfig:
    """Provide a stable tenant config without touching the database."""
    return TenantAgentConfig.create_default(tenant_id=conversation.tenant_id)


def _build_provider_mocks() -> tuple[SimpleNamespace, MagicMock, MagicMock]:
    provider_config = SimpleNamespace(
        provider_type=ProviderType.OPENAI,
        llm_model="qwen-plus",
        api_key_encrypted="encrypted-key",
        base_url=None,
        config={},
    )
    factory = MagicMock()
    factory.resolve_provider = AsyncMock(return_value=provider_config)

    encryption_service = MagicMock()
    encryption_service.decrypt.return_value = "decrypted-key"
    return provider_config, factory, encryption_service


def _build_fake_module(name: str, **attrs) -> ModuleType:
    module = ModuleType(name)
    for key, value in attrs.items():
        setattr(module, key, value)
    return module


@pytest.mark.unit
def test_workspace_context_does_not_grant_task_authority_from_catalog_membership() -> None:
    conversation = SimpleNamespace(
        workspace_id="workspace-1",
        linked_workspace_task_id=None,
        metadata={"source": "task_session"},
    )

    assert _workspace_context_from_conversation(conversation) is None


@pytest.mark.unit
def test_explicit_workspace_collaboration_context_is_not_promoted_to_worker() -> None:
    conversation = SimpleNamespace(
        workspace_id="workspace-1",
        linked_workspace_task_id=None,
        metadata={
            "workspace_id": "workspace-1",
            "source": "avernet_workspace_message",
        },
    )
    collaboration_context = {
        "context_type": "workspace_collaboration_runtime",
        "workspace_session_role": "leader",
        "workspace_scope": {"workspace_id": "workspace-1"},
    }

    merged = _merge_workspace_context_from_conversation(conversation, collaboration_context)

    assert merged == collaboration_context
    assert "workspace_binding" not in merged


@pytest.mark.unit
def test_runtime_credential_resolves_rust_environment_record_without_decrypting() -> None:
    """Rust environment records resolve the allow-listed variable only at execution."""
    provider = SimpleNamespace(
        provider_type=ProviderType.OPENAI,
        api_key_encrypted="encrypted-no-key-sentinel",
        base_url="https://api.openai.com/v1",
        config={
            "auth_method": "environment",
            "environment_variable": "OPENAI_API_KEY",
        },
    )
    decrypt = MagicMock()

    with patch.dict("os.environ", {"OPENAI_API_KEY": "sk-runtime-only"}):
        credential = AgentRuntimeBootstrapper._resolve_provider_runtime_credential(
            provider,
            decrypt,
        )

    assert credential == "sk-runtime-only"
    decrypt.assert_not_called()


@pytest.mark.unit
@pytest.mark.parametrize(
    ("config", "base_url", "environment"),
    [
        (
            {"auth_method": "environment", "environment_variable": "DATABASE_URL"},
            "https://api.openai.com/v1",
            {"DATABASE_URL": "postgresql://secret"},
        ),
        (
            {"auth_method": "environment", "environment_variable": "OPENAI_API_KEY"},
            "https://proxy.example/v1",
            {"OPENAI_API_KEY": "sk-runtime-only"},
        ),
        (
            {"auth_method": "environment", "environment_variable": "OPENAI_API_KEY"},
            "https://api.openai.com/v1",
            {},
        ),
    ],
)
def test_runtime_credential_rejects_invalid_environment_records(
    config: dict[str, str],
    base_url: str,
    environment: dict[str, str],
) -> None:
    """Missing, unallow-listed, or custom-origin environment credentials fail closed."""
    provider = SimpleNamespace(
        provider_type=ProviderType.OPENAI,
        api_key_encrypted="encrypted-no-key-sentinel",
        base_url=base_url,
        config=config,
    )
    decrypt = MagicMock()

    with (
        patch.dict("os.environ", environment, clear=True),
        pytest.raises(ProviderCredentialRequiredError),
    ):
        AgentRuntimeBootstrapper._resolve_provider_runtime_credential(provider, decrypt)


@pytest.mark.unit
def test_runtime_credential_accepts_custom_path_on_official_origin() -> None:
    """Custom base paths are allowed configuration and do not block env credentials."""
    provider = SimpleNamespace(
        provider_type=ProviderType.OPENAI,
        api_key_encrypted="encrypted-no-key-sentinel",
        base_url="https://api.openai.com/v1/tenant-path-token",
        config={
            "auth_method": "environment",
            "environment_variable": "OPENAI_API_KEY",
        },
    )
    decrypt = MagicMock()

    with patch.dict("os.environ", {"OPENAI_API_KEY": "sk-runtime-only"}, clear=True):
        credential = AgentRuntimeBootstrapper._resolve_provider_runtime_credential(
            provider,
            decrypt,
        )

    assert credential == "sk-runtime-only"
    decrypt.assert_not_called()

    decrypt.assert_not_called()


@pytest.mark.unit
def test_runtime_credential_never_passes_no_key_sentinel() -> None:
    """A no-key storage sentinel cannot become an Agent LLM API key."""
    provider = SimpleNamespace(
        provider_type=ProviderType.OPENAI,
        api_key_encrypted="encrypted-no-key-sentinel",
        base_url="https://api.openai.com/v1",
        config={},
    )
    decrypt = MagicMock(return_value=NO_API_KEY_SENTINEL)

    with pytest.raises(ProviderCredentialRequiredError):
        AgentRuntimeBootstrapper._resolve_provider_runtime_credential(provider, decrypt)

    decrypt.assert_called_once_with("encrypted-no-key-sentinel")


@pytest.mark.unit
@pytest.mark.asyncio
async def test_start_chat_actor_local_mode_uses_local_only(
    bootstrapper,
    conversation,
    tenant_agent_config,
):
    """Should execute locally without Ray when AGENT_RUNTIME_MODE=local."""
    _, factory, encryption_service = _build_provider_mocks()
    settings = SimpleNamespace(
        agent_runtime_mode="local",
        agent_max_tokens=4096,
        agent_max_steps=20,
    )
    created_tasks = []

    def _capture_task(coro, **kwargs):
        created_tasks.append(coro)
        coro.close()
        return MagicMock()

    fake_config_module = _build_fake_module(
        "src.configuration.config",
        get_settings=lambda: settings,
    )
    fake_provider_module = _build_fake_module(
        "src.infrastructure.llm.provider_factory",
        get_ai_service_factory=lambda: factory,
    )
    fake_encryption_module = _build_fake_module(
        "src.infrastructure.security.encryption_service",
        get_encryption_service=lambda: encryption_service,
    )
    descriptor = {
        "profile_id": "default-v2",
        "generation": 7,
        "digest": "a" * 64,
    }
    distribution = {
        "descriptor": descriptor,
        "snapshot": {"schema_version": 2},
        "envelope": {"version": 7},
    }

    with (
        patch.dict(
            "sys.modules",
            {
                "src.configuration.config": fake_config_module,
                "src.infrastructure.llm.provider_factory": fake_provider_module,
                "src.infrastructure.security.encryption_service": fake_encryption_module,
            },
        ),
        patch.object(
            bootstrapper,
            "_register_project_local",
            new_callable=AsyncMock,
        ) as register_local_mock,
        patch.object(
            bootstrapper,
            "_load_tenant_agent_config",
            new_callable=AsyncMock,
            return_value=tenant_agent_config,
        ),
        patch.object(bootstrapper, "_run_chat_local", new_callable=AsyncMock) as local_run_mock,
        patch(
            "src.application.services.agent.runtime_bootstrapper._current_plugin_distribution_v2",
            return_value=(descriptor, distribution),
        ),
        patch("asyncio.create_task", side_effect=_capture_task) as create_task_mock,
    ):
        actor_id = await bootstrapper.start_chat_actor(
            conversation=conversation,
            message_id="msg-1",
            user_message="hello",
            conversation_context=[],
            preferred_language="zh-CN",
            automation_run_id="msg-1",
        )

    assert actor_id == "agent:tenant-1:proj-1:default"
    register_local_mock.assert_awaited_once_with("tenant-1", "proj-1")
    local_run_mock.assert_not_awaited()
    queued = AgentRuntimeBootstrapper._local_chat_queues["conv-1"].get_nowait()
    assert queued.request.preferred_language == "zh-CN"
    assert queued.request.automation_run_id == queued.request.message_id == "msg-1"
    assert queued.request.plugin_generation == descriptor
    assert queued.request.plugin_distribution == distribution
    create_task_mock.assert_called_once()
    assert len(created_tasks) == 1


@pytest.mark.unit
@pytest.mark.asyncio
async def test_start_chat_actor_accepts_legacy_agent_definition_id(
    bootstrapper,
    conversation,
    tenant_agent_config,
):
    """Legacy conversation agent_config still selects the intended runtime agent."""
    conversation.agent_config = {"agent_definition_id": "agent-legacy"}
    _, factory, encryption_service = _build_provider_mocks()
    settings = SimpleNamespace(
        agent_runtime_mode="local",
        agent_max_tokens=4096,
        agent_max_steps=20,
    )
    fake_config_module = _build_fake_module(
        "src.configuration.config",
        get_settings=lambda: settings,
    )
    fake_provider_module = _build_fake_module(
        "src.infrastructure.llm.provider_factory",
        get_ai_service_factory=lambda: factory,
    )
    fake_encryption_module = _build_fake_module(
        "src.infrastructure.security.encryption_service",
        get_encryption_service=lambda: encryption_service,
    )

    with (
        patch.dict(
            "sys.modules",
            {
                "src.configuration.config": fake_config_module,
                "src.infrastructure.llm.provider_factory": fake_provider_module,
                "src.infrastructure.security.encryption_service": fake_encryption_module,
            },
        ),
        patch.object(
            bootstrapper,
            "_register_project_local",
            new_callable=AsyncMock,
        ),
        patch.object(
            bootstrapper,
            "_load_tenant_agent_config",
            new_callable=AsyncMock,
            return_value=tenant_agent_config,
        ),
        patch.object(
            bootstrapper,
            "_start_local_chat",
            new_callable=AsyncMock,
        ) as local_chat_mock,
    ):
        await bootstrapper.start_chat_actor(
            conversation=conversation,
            message_id="msg-1",
            user_message="hello",
            conversation_context=[],
        )

    local_chat_mock.assert_awaited_once()
    _conversation_id, _config, request = local_chat_mock.call_args.args
    assert request.agent_id == "agent-legacy"


@pytest.mark.unit
@pytest.mark.asyncio
async def test_start_chat_actor_local_workspace_worker_uses_subprocess(
    bootstrapper,
    conversation,
    tenant_agent_config,
):
    """Workspace worker local mode should survive API reload by using a subprocess."""
    _, factory, encryption_service = _build_provider_mocks()
    settings = SimpleNamespace(
        agent_runtime_mode="local",
        agent_max_tokens=4096,
        agent_max_steps=20,
    )
    fake_config_module = _build_fake_module(
        "src.configuration.config",
        get_settings=lambda: settings,
    )
    fake_provider_module = _build_fake_module(
        "src.infrastructure.llm.provider_factory",
        get_ai_service_factory=lambda: factory,
    )
    fake_encryption_module = _build_fake_module(
        "src.infrastructure.security.encryption_service",
        get_encryption_service=lambda: encryption_service,
    )

    with (
        patch.dict(
            "sys.modules",
            {
                "src.configuration.config": fake_config_module,
                "src.infrastructure.llm.provider_factory": fake_provider_module,
                "src.infrastructure.security.encryption_service": fake_encryption_module,
            },
        ),
        patch.object(
            bootstrapper,
            "_register_project_local",
            new_callable=AsyncMock,
        ) as register_local_mock,
        patch.object(
            bootstrapper,
            "_load_tenant_agent_config",
            new_callable=AsyncMock,
            return_value=tenant_agent_config,
        ),
        patch.object(bootstrapper, "_run_chat_local", new_callable=AsyncMock) as local_run_mock,
        patch.object(
            bootstrapper,
            "_start_local_subprocess_chat",
            new_callable=AsyncMock,
        ) as subprocess_mock,
    ):
        actor_id = await bootstrapper.start_chat_actor(
            conversation=conversation,
            message_id="msg-1",
            user_message="hello",
            conversation_context=[],
            app_model_context={"context_type": "workspace_worker_runtime"},
        )

    assert actor_id == "agent:tenant-1:proj-1:default"
    register_local_mock.assert_awaited_once_with("tenant-1", "proj-1")
    subprocess_mock.assert_awaited_once()
    local_run_mock.assert_not_called()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_start_chat_actor_restores_workspace_runtime_from_persisted_session(
    bootstrapper,
    conversation,
    tenant_agent_config,
):
    """Persisted workspace sessions should restore the selected agent and runtime context."""
    conversation.agent_config = {"selected_agent_id": "workspace-worker-agent"}
    conversation.workspace_id = "workspace-1"
    conversation.linked_workspace_task_id = "task-1"
    conversation.metadata = {
        "workspace_id": "workspace-1",
        "workspace_task_id": "task-1",
        "linked_workspace_task_id": "task-1",
        "root_goal_task_id": "root-1",
        "attempt_id": "attempt-1",
        "source": "workspace_worker_launch",
        "workspace_llm_stage": "worker_launch",
        "preferred_language": "zh-CN",
    }
    _, factory, encryption_service = _build_provider_mocks()
    settings = SimpleNamespace(
        agent_runtime_mode="local",
        agent_max_tokens=4096,
        agent_max_steps=20,
    )
    fake_config_module = _build_fake_module(
        "src.configuration.config",
        get_settings=lambda: settings,
    )
    fake_provider_module = _build_fake_module(
        "src.infrastructure.llm.provider_factory",
        get_ai_service_factory=lambda: factory,
    )
    fake_encryption_module = _build_fake_module(
        "src.infrastructure.security.encryption_service",
        get_encryption_service=lambda: encryption_service,
    )

    with (
        patch.dict(
            "sys.modules",
            {
                "src.configuration.config": fake_config_module,
                "src.infrastructure.llm.provider_factory": fake_provider_module,
                "src.infrastructure.security.encryption_service": fake_encryption_module,
            },
        ),
        patch.object(
            bootstrapper,
            "_register_project_local",
            new_callable=AsyncMock,
        ),
        patch.object(
            bootstrapper,
            "_load_tenant_agent_config",
            new_callable=AsyncMock,
            return_value=tenant_agent_config,
        ),
        patch.object(
            bootstrapper,
            "_start_local_subprocess_chat",
            new_callable=AsyncMock,
        ) as subprocess_mock,
    ):
        actor_id = await bootstrapper.start_chat_actor(
            conversation=conversation,
            message_id="msg-1",
            user_message="hello",
            conversation_context=[],
        )

    assert actor_id == "agent:tenant-1:proj-1:default"
    subprocess_mock.assert_awaited_once()
    _conversation_id, config, request = subprocess_mock.call_args.args
    assert config.max_steps == tenant_agent_config.max_work_plan_steps
    assert request.agent_id == "workspace-worker-agent"
    assert request.tenant_agent_config["max_work_plan_steps"] == (
        tenant_agent_config.max_work_plan_steps
    )
    assert request.app_model_context["context_type"] == "workspace_worker_runtime"
    assert "runtime_limits" not in request.app_model_context
    assert request.app_model_context["workspace_session_role"] == "worker"
    assert request.app_model_context["preferred_language"] == "zh-CN"
    assert request.app_model_context["workspace_binding"] == {
        "workspace_id": "workspace-1",
        "root_goal_task_id": "root-1",
        "workspace_task_id": "task-1",
        "linked_workspace_task_id": "task-1",
        "attempt_id": "attempt-1",
        "current_attempt_id": "attempt-1",
    }


@pytest.mark.unit
@pytest.mark.asyncio
async def test_start_chat_actor_restores_contract_runtime_without_hard_step_limit(
    bootstrapper,
    conversation,
    tenant_agent_config,
):
    """Persisted contract sessions should be workspace-bound without forcing 8/16 steps."""
    conversation.agent_config = {"selected_agent_id": "builtin:workspace-verifier"}
    conversation.workspace_id = "workspace-1"
    conversation.linked_workspace_task_id = "task-1"
    conversation.metadata = {
        "workspace_id": "workspace-1",
        "linked_workspace_task_id": "task-1",
        "workspace_llm_stage": "verification_judge",
        "current_plan_node_id": "node-1",
        "current_attempt_id": "attempt-1",
    }
    _, factory, encryption_service = _build_provider_mocks()
    settings = SimpleNamespace(
        agent_runtime_mode="local",
        agent_max_tokens=4096,
        agent_max_steps=20,
    )
    fake_config_module = _build_fake_module(
        "src.configuration.config",
        get_settings=lambda: settings,
    )
    fake_provider_module = _build_fake_module(
        "src.infrastructure.llm.provider_factory",
        get_ai_service_factory=lambda: factory,
    )
    fake_encryption_module = _build_fake_module(
        "src.infrastructure.security.encryption_service",
        get_encryption_service=lambda: encryption_service,
    )

    with (
        patch.dict(
            "sys.modules",
            {
                "src.configuration.config": fake_config_module,
                "src.infrastructure.llm.provider_factory": fake_provider_module,
                "src.infrastructure.security.encryption_service": fake_encryption_module,
            },
        ),
        patch.object(
            bootstrapper,
            "_register_project_local",
            new_callable=AsyncMock,
        ),
        patch.object(
            bootstrapper,
            "_load_tenant_agent_config",
            new_callable=AsyncMock,
            return_value=tenant_agent_config,
        ),
        patch.object(
            bootstrapper,
            "_start_local_subprocess_chat",
            new_callable=AsyncMock,
        ) as subprocess_mock,
    ):
        await bootstrapper.start_chat_actor(
            conversation=conversation,
            message_id="msg-1",
            user_message="hello",
            conversation_context=[],
        )

    subprocess_mock.assert_awaited_once()
    _conversation_id, config, request = subprocess_mock.call_args.args
    assert config.max_steps == tenant_agent_config.max_work_plan_steps
    assert request.agent_id == "builtin:workspace-verifier"
    assert request.app_model_context["workspace_session_role"] == "contract"
    assert "runtime_limits" not in request.app_model_context


@pytest.mark.unit
@pytest.mark.asyncio
async def test_local_workspace_subprocess_starts_new_session(bootstrapper, tmp_path):
    """Detached process sessions keep workspace workers alive across dev reloads."""
    request_path = tmp_path / "request.json"
    process = _FakeProcess(pid=123)

    config = ProjectAgentActorConfig(tenant_id="tenant-1", project_id="proj-1")
    request = ProjectChatRequest(
        conversation_id="conv-1",
        message_id="msg-1",
        user_message="hello",
        user_id="user-1",
    )

    with (
        patch.object(
            bootstrapper,
            "_write_local_subprocess_request",
            return_value=request_path,
        ),
        patch("asyncio.create_subprocess_exec", new_callable=AsyncMock) as subprocess_mock,
    ):
        subprocess_mock.return_value = process
        await bootstrapper._run_local_subprocess_chat_once("conv-1", config, request)

    subprocess_mock.assert_awaited_once()
    assert subprocess_mock.await_args.kwargs["start_new_session"] is True
    assert subprocess_mock.await_args.kwargs["env"]["MEMSTACK_POSTGRES_POOL_MODE"] == "null"
    assert "conv-1" not in AgentRuntimeBootstrapper._local_subprocesses


@pytest.mark.unit
@pytest.mark.asyncio
async def test_local_workspace_subprocess_queue_runs_fifo_without_replacement(
    bootstrapper,
) -> None:
    """Concurrent subprocess follow-ups should queue instead of replacing the active one."""
    first_started = asyncio.Event()
    release_first = asyncio.Event()
    started: list[str] = []
    config = ProjectAgentActorConfig(tenant_id="tenant-1", project_id="proj-1")
    first = ProjectChatRequest(
        conversation_id="conv-1",
        message_id="msg-1",
        user_message="hello",
        user_id="user-1",
    )
    second = ProjectChatRequest(
        conversation_id="conv-1",
        message_id="msg-2",
        user_message="hello again",
        user_id="user-1",
    )

    async def _run_once(
        conversation_id: str,
        _config: ProjectAgentActorConfig,
        request: ProjectChatRequest,
    ) -> None:
        assert conversation_id == "conv-1"
        started.append(request.message_id)
        if request.message_id == "msg-1":
            first_started.set()
            await release_first.wait()

    with (
        patch.object(bootstrapper, "_run_local_subprocess_chat_once", side_effect=_run_once),
        patch.object(
            AgentRuntimeBootstrapper,
            "_terminate_local_subprocess_locked",
            new_callable=AsyncMock,
        ) as terminate_mock,
    ):
        await bootstrapper._start_local_subprocess_chat("conv-1", config, first)
        await first_started.wait()
        await bootstrapper._start_local_subprocess_chat("conv-1", config, second)
        await asyncio.sleep(0)

        assert started == ["msg-1"]
        terminate_mock.assert_not_awaited()

        release_first.set()
        for _ in range(20):
            if started == ["msg-1", "msg-2"]:
                break
            await asyncio.sleep(0.01)

    assert started == ["msg-1", "msg-2"]


@pytest.mark.unit
@pytest.mark.asyncio
async def test_start_chat_actor_ray_mode_raises_when_router_unavailable(
    bootstrapper,
    conversation,
    tenant_agent_config,
):
    """Should fail fast instead of local fallback when AGENT_RUNTIME_MODE=ray."""
    _, factory, encryption_service = _build_provider_mocks()
    settings = SimpleNamespace(
        agent_runtime_mode="ray",
        agent_max_tokens=4096,
        agent_max_steps=20,
    )
    fake_actor_manager = ModuleType("src.infrastructure.agent.actor.actor_manager")
    fake_actor_manager.ensure_router_actor = AsyncMock(return_value=None)
    fake_actor_manager.get_or_create_actor = AsyncMock(return_value=None)
    fake_actor_manager.register_project = AsyncMock()

    fake_config_module = _build_fake_module(
        "src.configuration.config",
        get_settings=lambda: settings,
    )
    fake_provider_module = _build_fake_module(
        "src.infrastructure.llm.provider_factory",
        get_ai_service_factory=lambda: factory,
    )
    fake_encryption_module = _build_fake_module(
        "src.infrastructure.security.encryption_service",
        get_encryption_service=lambda: encryption_service,
    )

    with (
        patch.dict(
            "sys.modules",
            {
                "src.configuration.config": fake_config_module,
                "src.infrastructure.llm.provider_factory": fake_provider_module,
                "src.infrastructure.security.encryption_service": fake_encryption_module,
                "src.infrastructure.agent.actor.actor_manager": fake_actor_manager,
            },
        ),
        patch.object(bootstrapper, "_run_chat_local", new_callable=AsyncMock) as local_run_mock,
        patch.object(
            bootstrapper,
            "_register_project_local",
            new_callable=AsyncMock,
        ) as register_local_mock,
        patch.object(
            bootstrapper,
            "_load_tenant_agent_config",
            new_callable=AsyncMock,
            return_value=tenant_agent_config,
        ),
        pytest.raises(RuntimeError, match="AGENT_RUNTIME_MODE=ray"),
    ):
        await bootstrapper.start_chat_actor(
            conversation=conversation,
            message_id="msg-1",
            user_message="hello",
            conversation_context=[],
        )

    local_run_mock.assert_not_called()
    register_local_mock.assert_not_called()
    fake_actor_manager.ensure_router_actor.assert_awaited_once()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_start_chat_actor_workspace_worker_forces_ray_when_runtime_is_auto(
    bootstrapper,
    conversation,
    tenant_agent_config,
):
    """Workspace worker turns should not fall back to local when runtime mode is auto."""
    _, factory, encryption_service = _build_provider_mocks()
    settings = SimpleNamespace(
        agent_runtime_mode="auto",
        agent_max_tokens=4096,
        agent_max_steps=20,
    )
    fake_actor_manager = ModuleType("src.infrastructure.agent.actor.actor_manager")
    fake_actor_manager.ensure_router_actor = AsyncMock(return_value=None)
    fake_actor_manager.get_or_create_actor = AsyncMock(return_value=None)
    fake_actor_manager.register_project = AsyncMock()

    fake_config_module = _build_fake_module(
        "src.configuration.config",
        get_settings=lambda: settings,
    )
    fake_provider_module = _build_fake_module(
        "src.infrastructure.llm.provider_factory",
        get_ai_service_factory=lambda: factory,
    )
    fake_encryption_module = _build_fake_module(
        "src.infrastructure.security.encryption_service",
        get_encryption_service=lambda: encryption_service,
    )

    with (
        patch.dict(
            "sys.modules",
            {
                "src.configuration.config": fake_config_module,
                "src.infrastructure.llm.provider_factory": fake_provider_module,
                "src.infrastructure.security.encryption_service": fake_encryption_module,
                "src.infrastructure.agent.actor.actor_manager": fake_actor_manager,
            },
        ),
        patch.object(bootstrapper, "_run_chat_local", new_callable=AsyncMock) as local_run_mock,
        patch.object(
            bootstrapper,
            "_register_project_local",
            new_callable=AsyncMock,
        ) as register_local_mock,
        patch.object(
            bootstrapper,
            "_load_tenant_agent_config",
            new_callable=AsyncMock,
            return_value=tenant_agent_config,
        ),
        pytest.raises(RuntimeError, match="AGENT_RUNTIME_MODE=ray"),
    ):
        await bootstrapper.start_chat_actor(
            conversation=conversation,
            message_id="msg-1",
            user_message="hello",
            conversation_context=[],
            app_model_context={"context_type": "workspace_worker_runtime"},
        )

    local_run_mock.assert_not_called()
    register_local_mock.assert_not_called()
    fake_actor_manager.ensure_router_actor.assert_awaited_once()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_bootstrap_agent_orchestrator_binds_generation_owned_runtime(bootstrapper):
    """Multi-agent bootstrap must bind through the admitted generation runtime."""
    bind_orchestrator = AsyncMock(return_value="agent-orchestrator")
    fake_agent_worker_runtime_module = _build_fake_module(
        "plugins.business.agent.backend.builtin.agent_worker_runtime",
        bind_current_agent_orchestrator_v2=bind_orchestrator,
    )

    with patch.dict(
        "sys.modules",
        {
            "plugins.business.agent.backend.builtin.agent_worker_runtime": (
                fake_agent_worker_runtime_module
            ),
        },
    ):
        await bootstrapper._bootstrap_agent_orchestrator()

    bind_orchestrator.assert_awaited_once()
    assert bind_orchestrator.await_args.kwargs["owner"] is AgentRuntimeBootstrapper
    spawn_executor = bind_orchestrator.await_args.kwargs["spawn_executor"]
    assert getattr(spawn_executor, "__self__", None) is bootstrapper
    assert (
        getattr(spawn_executor, "__func__", None)
        is AgentRuntimeBootstrapper.launch_spawned_agent_session
    )
    session_turn_executor = bind_orchestrator.await_args.kwargs["session_turn_executor"]
    assert getattr(session_turn_executor, "__self__", None) is bootstrapper
    assert (
        getattr(session_turn_executor, "__func__", None)
        is AgentRuntimeBootstrapper.launch_agent_session_turn
    )


@pytest.mark.unit
@pytest.mark.asyncio
async def test_local_runtime_rebinds_orchestrator_for_every_admitted_generation(
    bootstrapper,
    monkeypatch,
):
    """Process bootstrap is once-only, while generation binding happens per admission."""
    monkeypatch.setattr(AgentRuntimeBootstrapper, "_local_bootstrapped", True)

    with patch.object(
        bootstrapper,
        "_bootstrap_agent_orchestrator",
        new_callable=AsyncMock,
    ) as bind_orchestrator:
        await bootstrapper._ensure_local_runtime_bootstrapped()
        await bootstrapper._ensure_local_runtime_bootstrapped()

    assert bind_orchestrator.await_count == 2


@pytest.mark.unit
@pytest.mark.asyncio
async def test_start_chat_actor_auto_mode_falls_back_to_local(
    bootstrapper,
    conversation,
    tenant_agent_config,
):
    """Should fallback to local execution when AGENT_RUNTIME_MODE=auto and Ray actor is unavailable."""
    _, factory, encryption_service = _build_provider_mocks()
    settings = SimpleNamespace(
        agent_runtime_mode="auto",
        agent_max_tokens=4096,
        agent_max_steps=20,
    )
    created_tasks = []

    def _capture_task(coro, **kwargs):
        created_tasks.append(coro)
        coro.close()
        return MagicMock()

    fake_actor_manager = ModuleType("src.infrastructure.agent.actor.actor_manager")
    fake_actor_manager.ensure_router_actor = AsyncMock(return_value=None)
    fake_actor_manager.get_or_create_actor = AsyncMock(return_value=None)
    fake_actor_manager.register_project = AsyncMock()

    fake_config_module = _build_fake_module(
        "src.configuration.config",
        get_settings=lambda: settings,
    )
    fake_provider_module = _build_fake_module(
        "src.infrastructure.llm.provider_factory",
        get_ai_service_factory=lambda: factory,
    )
    fake_encryption_module = _build_fake_module(
        "src.infrastructure.security.encryption_service",
        get_encryption_service=lambda: encryption_service,
    )

    with (
        patch.dict(
            "sys.modules",
            {
                "src.configuration.config": fake_config_module,
                "src.infrastructure.llm.provider_factory": fake_provider_module,
                "src.infrastructure.security.encryption_service": fake_encryption_module,
                "src.infrastructure.agent.actor.actor_manager": fake_actor_manager,
            },
        ),
        patch.object(
            bootstrapper,
            "_register_project_local",
            new_callable=AsyncMock,
        ) as register_local_mock,
        patch.object(
            bootstrapper,
            "_load_tenant_agent_config",
            new_callable=AsyncMock,
            return_value=tenant_agent_config,
        ),
        patch.object(bootstrapper, "_run_chat_local", new_callable=AsyncMock),
        patch("asyncio.create_task", side_effect=_capture_task) as create_task_mock,
    ):
        actor_id = await bootstrapper.start_chat_actor(
            conversation=conversation,
            message_id="msg-1",
            user_message="hello",
            conversation_context=[],
        )

    assert actor_id == "agent:tenant-1:proj-1:default"
    fake_actor_manager.register_project.assert_awaited_once_with("tenant-1", "proj-1")
    register_local_mock.assert_awaited_once_with("tenant-1", "proj-1")
    create_task_mock.assert_called_once()
    assert len(created_tasks) == 1


@pytest.mark.unit
@pytest.mark.asyncio
async def test_start_local_chat_queues_same_conversation_fifo(bootstrapper) -> None:
    """Concurrent local follow-ups for the same conversation should execute FIFO."""
    first_started = asyncio.Event()
    release_first = asyncio.Event()
    started: list[str] = []
    config = ProjectAgentActorConfig(tenant_id="tenant-1", project_id="proj-1")
    first = ProjectChatRequest(
        conversation_id="conv-1",
        message_id="msg-1",
        user_message="hello",
        user_id="user-1",
    )
    second = ProjectChatRequest(
        conversation_id="conv-1",
        message_id="msg-2",
        user_message="hello again",
        user_id="user-1",
    )

    async def _run_local(
        _config: ProjectAgentActorConfig,
        request: ProjectChatRequest,
        abort_signal: asyncio.Event | None = None,
    ) -> None:
        assert abort_signal is not None
        started.append(request.message_id)
        if request.message_id == "msg-1":
            first_started.set()
            await release_first.wait()

    with patch.object(bootstrapper, "_run_chat_local", side_effect=_run_local):
        await bootstrapper._start_local_chat("conv-1", config, first)
        await first_started.wait()
        await bootstrapper._start_local_chat("conv-1", config, second)
        await asyncio.sleep(0)

        assert started == ["msg-1"]

        release_first.set()
        for _ in range(20):
            if started == ["msg-1", "msg-2"]:
                break
            await asyncio.sleep(0.01)

    assert started == ["msg-1", "msg-2"]


@pytest.mark.unit
@pytest.mark.asyncio
async def test_cancel_local_chat_discards_pending_queue(bootstrapper) -> None:
    """Cancellation should stop the active turn and prevent queued ghost turns."""
    first_started = asyncio.Event()
    started: list[str] = []
    config = ProjectAgentActorConfig(tenant_id="tenant-1", project_id="proj-1")
    first = ProjectChatRequest(
        conversation_id="conv-1",
        message_id="msg-1",
        user_message="hello",
        user_id="user-1",
    )
    second = ProjectChatRequest(
        conversation_id="conv-1",
        message_id="msg-2",
        user_message="hello again",
        user_id="user-1",
    )

    async def _run_local(
        _config: ProjectAgentActorConfig,
        request: ProjectChatRequest,
        abort_signal: asyncio.Event | None = None,
    ) -> None:
        assert abort_signal is not None
        started.append(request.message_id)
        first_started.set()
        await asyncio.Event().wait()

    with patch.object(bootstrapper, "_run_chat_local", side_effect=_run_local):
        await bootstrapper._start_local_chat("conv-1", config, first)
        await first_started.wait()
        await bootstrapper._start_local_chat("conv-1", config, second)

        cancelled = await AgentRuntimeBootstrapper.cancel_local_chat("conv-1")
        await asyncio.sleep(0)

    assert cancelled is True
    assert started == ["msg-1"]
    assert "conv-1" not in AgentRuntimeBootstrapper._local_chat_queues


@pytest.mark.unit
@pytest.mark.asyncio
async def test_local_chat_tracking_does_not_cancel_previous_task() -> None:
    """Tracking a local worker should not cancel previous work by itself."""
    previous_abort = asyncio.Event()
    previous_task = _FakeTask()

    current_abort = asyncio.Event()
    current_task = _FakeTask()

    await AgentRuntimeBootstrapper._track_local_chat_task("conv-1", previous_task, previous_abort)
    await AgentRuntimeBootstrapper._track_local_chat_task("conv-1", current_task, current_abort)

    assert previous_task.cancel_called is False
    assert previous_abort.is_set() is False


@pytest.mark.unit
@pytest.mark.asyncio
async def test_cancel_local_chat_sets_abort_and_cancels_task() -> None:
    """cancel_local_chat should set abort signal and cancel active local task."""
    abort_signal = asyncio.Event()
    task = _FakeTask()

    await AgentRuntimeBootstrapper._track_local_chat_task("conv-1", task, abort_signal)

    cancelled = await AgentRuntimeBootstrapper.cancel_local_chat("conv-1")

    assert cancelled is True
    assert abort_signal.is_set()
    assert task.cancel_called is True


@pytest.mark.unit
@pytest.mark.asyncio
async def test_cancel_local_chat_terminates_subprocess(tmp_path) -> None:
    """cancel_local_chat should also stop detached workspace worker processes."""
    request_path = tmp_path / "request.json"
    request_path.write_text("{}", encoding="utf-8")
    process = _FakeProcess(pid=333)
    AgentRuntimeBootstrapper._local_subprocesses["conv-1"] = process
    AgentRuntimeBootstrapper._local_subprocess_request_paths["conv-1"] = request_path

    cancelled = await AgentRuntimeBootstrapper.cancel_local_chat("conv-1")

    assert cancelled is True
    assert process.terminate_called is True
    assert "conv-1" not in AgentRuntimeBootstrapper._local_subprocesses
    assert not request_path.exists()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_cancel_local_chat_terminates_orphaned_subprocess(monkeypatch) -> None:
    """cancel_local_chat should stop detached workers lost across API restarts."""
    scans = iter([[444], []])
    signals: list[tuple[int, int]] = []

    monkeypatch.setattr(
        AgentRuntimeBootstrapper,
        "_find_orphan_local_subprocess_pids",
        staticmethod(lambda _conversation_id: next(scans)),
    )
    monkeypatch.setattr(
        AgentRuntimeBootstrapper,
        "_signal_process_group",
        staticmethod(lambda pid, sig: signals.append((pid, sig))),
    )
    monkeypatch.setattr(
        AgentRuntimeBootstrapper,
        "_remove_local_subprocess_request_files",
        staticmethod(lambda _conversation_id: None),
    )

    async def _no_sleep(_seconds: float) -> None:
        return None

    monkeypatch.setattr(asyncio, "sleep", _no_sleep)

    cancelled = await AgentRuntimeBootstrapper.cancel_local_chat("conv-1")

    assert cancelled is True
    assert signals == [(444, signal.SIGTERM)]


@pytest.mark.unit
@pytest.mark.asyncio
async def test_has_running_local_subprocess_reflects_process_returncode(monkeypatch) -> None:
    """Snapshot recovery can use the tracked detached worker as a liveness signal."""
    monkeypatch.setattr(
        AgentRuntimeBootstrapper,
        "_local_subprocess_pid_is_running",
        staticmethod(lambda _pid: True),
    )
    AgentRuntimeBootstrapper._local_subprocesses["conv-running"] = _FakeProcess(pid=444)
    AgentRuntimeBootstrapper._local_subprocesses["conv-finished"] = _FakeProcess(
        pid=555,
        returncode=0,
    )

    assert await AgentRuntimeBootstrapper.has_running_local_subprocess("conv-running") is True
    assert await AgentRuntimeBootstrapper.has_running_local_subprocess("conv-finished") is False
    assert await AgentRuntimeBootstrapper.has_running_local_subprocess("conv-missing") is False


@pytest.mark.unit
@pytest.mark.asyncio
async def test_has_running_local_subprocess_drops_dead_tracked_pid(
    monkeypatch,
    tmp_path,
) -> None:
    """A stale tracked Process object should not suppress workspace recovery forever."""
    request_path = tmp_path / "request.json"
    request_path.write_text("{}", encoding="utf-8")
    AgentRuntimeBootstrapper._local_subprocesses["conv-stale"] = _FakeProcess(pid=444)
    AgentRuntimeBootstrapper._local_subprocess_request_paths["conv-stale"] = request_path

    monkeypatch.setattr(
        AgentRuntimeBootstrapper,
        "_local_subprocess_pid_is_running",
        staticmethod(lambda _pid: False),
    )
    monkeypatch.setattr(
        AgentRuntimeBootstrapper,
        "_find_orphan_local_subprocess_pids",
        staticmethod(lambda _conversation_id: []),
    )

    assert await AgentRuntimeBootstrapper.has_running_local_subprocess("conv-stale") is False
    assert "conv-stale" not in AgentRuntimeBootstrapper._local_subprocesses
    assert not request_path.exists()


@pytest.mark.unit
@pytest.mark.asyncio
async def test_has_running_local_subprocess_ignores_orphaned_processes(monkeypatch) -> None:
    """Lost orphan workers should be cancellable, but must not suppress recovery."""
    monkeypatch.setattr(
        AgentRuntimeBootstrapper,
        "_find_orphan_local_subprocess_pids",
        staticmethod(lambda _conversation_id: [444]),
    )

    assert await AgentRuntimeBootstrapper.has_running_local_subprocess("conv-orphan") is False


async def test_in_process_chat_acquires_enabled_workspace_runtime(bootstrapper) -> None:
    from contextlib import asynccontextmanager

    from src.infrastructure.plugins.v2.workspace_core_runtime import (
        WORKSPACE_CORE_RUNTIME_MODULE_V2,
        WORKSPACE_CORE_RUNTIME_SERVICE_V2,
        WorkspaceCoreRuntimeServiceV2,
    )

    runtime = MagicMock(spec=WorkspaceCoreRuntimeServiceV2)
    runtime.dispose = AsyncMock()
    factory = AsyncMock(return_value=runtime)
    context = MagicMock()
    disposers = []

    async def acquire(effect, **_kwargs):
        disposers.append(await effect())

    context.effect = acquire

    class Admission:
        def __init__(self, definitions, *, archive_loader):
            from src.application.services.publication_archive_loader_v2 import (
                load_agent_generation_archives_v2,
            )

            assert archive_loader is load_agent_generation_archives_v2
            self.definition = next(
                item for item in definitions if item.module_ref == WORKSPACE_CORE_RUNTIME_MODULE_V2
            )

        @asynccontextmanager
        async def admit(self, **_kwargs):
            await self.definition.apply(context, {"strategy": "avernet-client"})
            yield context

        async def close(self):
            for dispose in disposers:
                await dispose()

    config = ProjectAgentActorConfig(tenant_id="tenant-1", project_id="proj-1")
    request = ProjectChatRequest(
        conversation_id="factory-conversation",
        message_id="factory-message",
        user_id="user-1",
        user_message="verify runtime",
    )
    agent = MagicMock()
    agent.initialize = AsyncMock(return_value=True)
    prepare = AsyncMock()
    execute = AsyncMock(return_value=SimpleNamespace(is_error=False, event_count=1))
    publish_error = AsyncMock()
    with (
        patch(
            "src.application.services.wasm_operation_authority_v2.prepare_agent_wasm_tools_v2",
            prepare,
        ),
        patch(
            "plugins.business.agent.engine.react.project_react_agent.ProjectReActAgent",
            return_value=agent,
        ),
        patch("src.infrastructure.agent.actor.execution.execute_project_chat", execute),
        patch("src.infrastructure.agent.actor.execution._publish_error_event", publish_error),
        patch(
            "src.infrastructure.plugins.v2.runtime_host.DataPlaneGenerationAdmissionV2", Admission
        ),
        patch(
            "plugins.business.agent.backend.builtin.agent_worker_runtime.agent_worker_workspace_core_runtime_factory_v2",
            factory,
        ),
        patch.object(bootstrapper, "_ensure_local_runtime_bootstrapped", AsyncMock()),
    ):
        await bootstrapper._run_chat_local(config, request)

    prepare.assert_awaited_once_with(context)
    publish_error.assert_not_awaited()
    factory.assert_awaited_once_with()
    context.provide.assert_called_once_with(
        WORKSPACE_CORE_RUNTIME_SERVICE_V2, runtime, label="workspace-core-runtime-provider"
    )
    execute.assert_awaited_once()
    runtime.dispose.assert_awaited_once()


@pytest.mark.unit
async def test_cancel_exact_local_turn_preserves_next_queued_turn(bootstrapper) -> None:
    first_started = asyncio.Event()
    second_finished = asyncio.Event()
    turn_tasks = []
    config = ProjectAgentActorConfig(tenant_id="tenant-1", project_id="proj-1")

    async def run_local(_config, request, abort_signal=None):
        if request.message_id == "first":
            turn_tasks.append(asyncio.current_task())
            first_started.set()
            await asyncio.Event().wait()
        else:
            second_finished.set()

    with patch.object(bootstrapper, "_run_chat_local", side_effect=run_local):
        for message_id in ("first", "second"):
            await bootstrapper._start_local_chat(
                "conv-1",
                config,
                ProjectChatRequest(
                    conversation_id="conv-1",
                    message_id=message_id,
                    user_message="hello",
                    user_id="u",
                ),
            )
        await first_started.wait()
        turn_tasks[0].cancel()
        await asyncio.wait_for(second_finished.wait(), timeout=1)
