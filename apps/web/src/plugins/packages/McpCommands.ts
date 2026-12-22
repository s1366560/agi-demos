import type { WorkspacePorts } from '@agistack/dev-workspace-ui/runtime';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';

type Mount = NonNullable<WorkspacePorts['mcp']>['mountExecd'];

// A workspace can request only the two existing execd operations. The host
// keeps the MCP SDK, including its page lease, out of the workspace's ports.
export function mcpCommands(owner: string, sdk?: PluginUiSdk, lease?: UiLeaseDto): WorkspacePorts['mcp'] {
  if (owner !== 'agistack.dev-workspace' || sdk?.pluginId !== 'agistack.mcp' ||
      !lease || lease.plugin_id !== sdk.pluginId || sdk.execution?.id !== lease.lease_id ||
      sdk.execution.generation !== lease.generation) return null;
  const execdModes = async () => {
    if (!sdk.commands.available('capabilities.status')) return [];
    const caps = await sdk.routes.fetch<unknown>('/capabilities');
    if (!sdk.commands.available('capabilities.status') || !caps || typeof caps !== 'object' ||
        !('can_manage' in caps) || caps.can_manage !== true ||
        !('transports' in caps) || !Array.isArray(caps.transports) || !('execd_modes' in caps)) return [];
    const modes = caps.execd_modes;
    return Array.isArray(modes) ? ['local','docker','ssh'].filter(mode => modes.includes(mode)) : [];
  };
  return {
    execdModes,
    async mountExecd({name, mode, target, workspace_root, binary_path, call_timeout_ms}) {
      if (typeof name !== 'string' || typeof workspace_root !== 'string' ||
          (target !== null && typeof target !== 'string') || binary_path !== null ||
          (call_timeout_ms !== null && !Number.isSafeInteger(call_timeout_ms)) ||
          !(await execdModes()).includes(mode) || !sdk.commands.available('capabilities.status')) {
        throw Error('MCP mount unavailable');
      }
      const body: Parameters<Mount>[0] = { name, mode, target, workspace_root, binary_path, call_timeout_ms };
      const result = await sdk.routes.fetch<Awaited<ReturnType<Mount>>>('/execd/mount', {
        method:'POST', body:JSON.stringify(body),
      });
      if (!sdk.commands.available('capabilities.status') || result?.name !== name ||
          !Number.isSafeInteger(result.tool_count) || result.tool_count < 0) {
        throw Error('Invalid MCP mount result');
      }
      return { name:result.name, tool_count:result.tool_count };
    },
  };
}
