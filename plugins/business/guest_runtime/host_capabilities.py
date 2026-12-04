"""Guest implementations supplied by this application deployment, keyed by operation."""

from types import MappingProxyType

from plugins.business.agent.guest.dispatch import OPERATIONS as AGENT
from plugins.business.automation.guest.dispatch import OPERATIONS as AUTOMATION
from plugins.business.billing.guest.dispatch import OPERATIONS as BILLING
from plugins.business.environments.guest.dispatch import OPERATIONS as ENVIRONMENTS
from plugins.business.knowledge.guest.dispatch import OPERATIONS as KNOWLEDGE
from plugins.business.workspace.guest.dispatch import OPERATIONS as WORKSPACE

# Only the operation names and their owners cross the composition boundary.
# The callable remains in its package and executes in the guest.
CAPABILITIES = MappingProxyType(
    {
        operation: plugin
        for plugin, operations in (
            ("memstack-agent", AGENT),
            ("memstack-automation", AUTOMATION),
            ("memstack-billing", BILLING),
            ("memstack-environments", ENVIRONMENTS),
            ("memstack-knowledge", KNOWLEDGE),
            ("memstack-workspace", WORKSPACE),
        )
        for operation in operations
    }
)
