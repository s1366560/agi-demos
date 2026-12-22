import { expect, it } from 'vitest';
import { clientPluginRegistry } from '../../host/PluginUiSdk';
import { AgentProvider as FrameProvider } from '@/plugins/packages/AgentProvider';
import { agentSurface } from '@/host/frame/agentSurface';
import { activePackageProviders } from '@/plugins/packages';

it('mounts the authorized observability view and AgentRuntimeProvider without a static registration', async () => {
  const { agistackUi, ObservabilityPanel } = await import('@agistack/observability-ui');
  expect(agistackUi.views.observability).toBe(ObservabilityPanel);
  expect(agistackUi.views).not.toHaveProperty('telemetry');
  expect(clientPluginRegistry.getView('agistack.observability:observability')).toBeUndefined();
  expect(clientPluginRegistry.getView('agistack.observability:telemetry')).toBeUndefined();
  const providers = activePackageProviders(['agistack.agent-runtime'], {chat:agentSurface(()=>null)});
  expect(providers.map((p) => p.pluginId)).toEqual(['agistack.agent-runtime']);
  expect(providers[0].provider).toBe(FrameProvider);
});
