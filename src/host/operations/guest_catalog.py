"""Guest tool names that can be classified without importing business packages.

The package kernel image does not ship ``plugins/``. These tables are the host-owned
copy of the guest dispatch maps and must stay equal to them.
"""

from __future__ import annotations

BUSINESS_TOOLS: dict[str, dict[str, str]] = {
    "memstack-workspace": {
        "workspace.list-directory": "app.workspace.directory.read",
        "workspace.read-workspace": "app.workspace.detail.read",
        "workspace.create-workspace": "app.workspace.create",
        "workspace.update-workspace": "app.workspace.settings.update",
        "workspace.list-members": "app.workspace.members.read",
        "workspace.change-members": "app.workspace.members.write",
        "workspace.list-posts": "app.workspace.posts.read",
        "workspace.change-posts": "app.workspace.posts.write",
        "workspace.list-tasks": "app.workspace.tasks.read",
        "workspace.change-tasks": "app.workspace.tasks.write",
        "workspace.blackboard-read": "app.workspace.blackboard.read",
        "workspace.blackboard-change": "app.workspace.blackboard.write",
        "workspace.read-project-overview": "app.workspace.overview.read",
        "workspace.read-group-chat": "app.workspace.chat.read",
        "workspace.send-group-message": "app.workspace.chat.send",
    },
    "memstack-knowledge": {
        "knowledge.list-memories": "app.knowledge.memories.read",
        "knowledge.read-memory": "app.knowledge.memories.read",
        "knowledge.save-memory": "app.knowledge.memories.write",
        "knowledge.list-entities": "app.knowledge.entities.list",
        "knowledge.list-communities": "app.knowledge.communities.list",
        "knowledge.entity-types": "app.knowledge.entities.types",
        "knowledge.entity-relationships": "app.knowledge.entities.relationships",
        "knowledge.delete-memory": "app.knowledge.memories.delete",
        "knowledge.reindex-memory": "app.knowledge.memories.reindex",
        "knowledge.index-status": "app.knowledge.memories.index_status",
        "knowledge.optimize-content": "app.knowledge.memories.optimize",
        "knowledge.read-graph": "app.knowledge.graph.read",
        "knowledge.read-subgraph": "app.knowledge.graph.subgraph",
        "knowledge.search-project": "app.knowledge.search",
    },
    "memstack-automation": {
        "automation.list-playbooks": "app.automation.playbooks.read",
        "automation.list-schedules": "app.automation.schedules.read",
        "automation.save-schedule": "app.automation.schedules.write",
        "automation.run-schedule": "app.automation.schedules.run",
        "automation.delete-schedule": "app.automation.schedules.delete",
        "automation.list-patterns": "app.automation.patterns.read",
        "automation.delete-pattern": "app.automation.patterns.delete",
        "automation.list-verdicts": "app.automation.verdicts.read",
        "automation.read-events": "app.automation.events.read",
        "automation.event-types": "app.automation.events.types",
        "automation.list-webhooks": "app.automation.webhooks.read",
        "automation.create-webhook": "app.automation.webhooks.create",
        "automation.update-webhook": "app.automation.webhooks.update",
        "automation.delete-webhook": "app.automation.webhooks.delete",
        "automation.schedule-conversations": "app.automation.conversations.read",
    },
    "memstack-environments": {
        "environments.sandbox-status": "app.environments.sandbox.read",
        "environments.prepare-sandbox": "app.environments.sandbox.prepare",
        "environments.authorize-run-terminal": "app.environments.terminal.authorize",
        "environments.environment-inventory": "app.environments.inventory.read",
        "environments.write-cluster": "app.environments.clusters.write",
        "environments.delete-cluster": "app.environments.clusters.delete",
        "environments.restart-sandbox": "app.environments.sandbox.restart",
        "environments.terminate-sandbox": "app.environments.sandbox.terminate",
        "environments.project-terminal": "app.environments.terminal.interact",
        "environments.project-desktop": "app.environments.desktop.interact",
        "environments.list-runner-pools": "app.environments.runners.read",
        "environments.create-runner-pool": "app.environments.runners.create",
        "environments.register-runner": "app.environments.runners.register",
        "environments.read-deploys": "app.environments.deploys.read",
        "environments.change-deploy": "app.environments.deploys.write",
        "environments.read-instance-templates": "app.environments.templates.read",
        "environments.change-instance-template": "app.environments.templates.write",
        "environments.create-runtime-instance": "app.environments.instances.create",
        "environments.read-runtime-pool": "app.environments.pool.read",
        "environments.control-runtime-pool": "app.environments.pool.control",
        "environments.set-runtime-pool-tier": "app.environments.pool.tier",
    },
    "memstack-billing": {
        "billing.tenant-account": "app.billing.account.read",
        "billing.change-plan": "app.billing.plan.write",
        "billing.billing-details": "app.billing.account.read",
    },
}

AGENT_TOOLS: dict[str, str] = {
    "agent.chat-list": "app.agent.list",
    "agent.chat-create": "app.agent.create",
    "agent.chat-history": "app.agent.history",
    "agent.chat-turn": "app.agent.turn",
    "agent.chat-follow": "app.agent.follow",
    "agent.chat-cancel": "app.agent.cancel",
    "agent.chat-rename": "app.agent.rename",
    "agent.chat-interactions": "app.agent.interactions",
    "agent.chat-respond": "app.agent.respond",
    "agent.chat-upload": "app.agent.attachments",
    "agent.chat-attached-turn": "app.agent.attachments.turn",
    "agent.activity-list": "app.agent.activity.read",
    "agent.activity-mark": "app.agent.activity.receipts",
    "agent.review-latest": "app.agent.review.latest",
    "agent.review-details": "app.agent.review.details",
    "agent.dashboard-read": "app.agent.dashboard.read",
    "agent.dashboard-trace": "app.agent.dashboard.trace",
    "agent.dashboard-configure": "app.agent.dashboard.configure",
    "agent.chat-composer-read": "app.agent.composer.read",
    "agent.chat-composer-save": "app.agent.composer.save",
    "agent.chat-models": "app.agent.composer.models",
    "agent.chat-project-context": "app.agent.composer.context",
    "agent.chat-save-template": "app.agent.templates.save",
    "agent.chat-canvas-files": "app.agent.canvas.files",
    "agent.chat-welcome": "app.agent.composer.welcome",
    "agent.chat-lifecycle-control": "app.agent.lifecycle.control",
    "agent.chat-voice-authorize": "app.agent.voice.authorize",
    "agent.chat-socket": "app.agent.chat.socket",
    "agent.subagent-control": "app.agent.subagent.control",
    "agent.sandbox-bytes": "app.agent.sandbox.bytes",
    "agent.plan-read": "app.agent.plan.read",
    "agent.definitions": "app.agent.definitions",
    "agent.tenant-session-list": "app.agent.tenant.list",
    "agent.tenant-session-create": "app.agent.tenant.create",
    "agent.tenant-session-open": "app.agent.tenant.open",
    "agent.event-replay": "app.agent.event_replay.read",
    "agent.execution-status": "app.agent.execution_status.read",
    "agent.reflection-playbooks": "app.agent.reflection.playbooks",
    "agent.reflection-verdicts": "app.agent.reflection.verdicts",
}


# The published tenant Agent commands use their original project-era permission names.
# Keep the public permission separate from the internal tenant-only channel.
TENANT_AGENT_COMMANDS = {
    "app.agent.tenant.list": ("tenant-session-list", "app.agent.list"),
    "app.agent.tenant.create": ("tenant-session-create", "app.agent.create"),
    "app.agent.tenant.open": ("tenant-session-open", "app.agent.history"),
}


def host_capabilities() -> frozenset[str]:
    """Closed set of host powers a signed command may name.

    A package cannot extend this set. Installation approval is still required
    before a named power is granted.
    """

    from src.host.operations.capability_providers import PROVIDERS

    names = {operation for table in BUSINESS_TOOLS.values() for operation in table.values()}
    names.update(AGENT_TOOLS.values())
    names.update(PROVIDERS)
    return frozenset(names)


def catalog_operation(plugin_id: str, tool: str, host_operation: str | None) -> str | None:
    """Return the guest operation when the plugin tree itself is not on this image."""
    table: dict[str, str] | None
    if plugin_id == "memstack-agent":
        table = AGENT_TOOLS
    else:
        table = BUSINESS_TOOLS.get(plugin_id)
    if table is None:
        return None
    if tool in table:
        return table[tool]
    if host_operation is not None and host_operation in set(table.values()):
        return host_operation
    return None
