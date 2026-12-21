import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useMemo, type ReactNode } from 'react';
import { recoveryStore } from '@/host/useRecoveryStore';

export function PackageRecovery({ sdk, Provider, children, scoped = true }: {
  scoped?: boolean;
  sdk: PluginUiSdk; Provider?: typeof import('@agistack/agent-runtime-ui').RecoveryProvider; children: ReactNode;
}) {
  const recovery = useMemo(() => {
    const p = sdk.auth.getPrincipal();
    const owner = p?.tenant_id && p.user_id ? JSON.stringify([p.tenant_id, p.user_id, p.project_id ?? 'default']) : '';
    return (session: string) => recoveryStore(owner, sdk.pluginId, session, scoped);
  }, [sdk, scoped]);
  return Provider ? <Provider value={recovery}>{children}</Provider> : children;
}
