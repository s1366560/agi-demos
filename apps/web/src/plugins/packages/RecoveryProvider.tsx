import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useMemo, type ReactNode } from 'react';
import { RecoveryProvider as StaticAgentRecovery } from '@agistack/agent-runtime-ui/recovery';
import { RecoveryProvider as BotRecovery } from '@agistack/bot-ui/recovery';
import { recoveryStore } from '@/host/useRecoveryStore';

export function RecoveryProvider({ owner, children }: { owner: string; children: ReactNode }) {
  const agent = useMemo(() => (session: string) => recoveryStore(owner, 'agistack.agent-runtime', session), [owner]);
  const bot = useMemo(() => (session: string) => recoveryStore(owner, 'agistack.bot', session), [owner]);
  return <StaticAgentRecovery value={agent}><BotRecovery value={bot}>{children}</BotRecovery></StaticAgentRecovery>;
}

export function PackageRecovery({ sdk, Provider, children }: {
  sdk: PluginUiSdk; Provider?: typeof StaticAgentRecovery; children: ReactNode;
}) {
  const recovery = useMemo(() => {
    const p = sdk.auth.getPrincipal();
    const owner = p?.tenant_id && p.user_id ? JSON.stringify([p.tenant_id, p.user_id, p.project_id ?? 'default']) : '';
    return (session: string) => recoveryStore(owner, sdk.pluginId, session);
  }, [sdk]);
  return Provider ? <Provider value={recovery}>{children}</Provider> : children;
}
