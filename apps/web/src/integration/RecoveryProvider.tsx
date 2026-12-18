import { useMemo, type ReactNode } from 'react';
import { RecoveryProvider as AgentRecovery } from '@agistack/agent-runtime-ui/recovery';
import { RecoveryProvider as BotRecovery } from '@agistack/bot-ui/recovery';
import { recoveryStore } from '@/host/useRecoveryStore';

export function RecoveryProvider({ owner, children }: { owner: string; children: ReactNode }) {
  const agent = useMemo(() => (session: string) => recoveryStore(owner, 'agistack.agent-runtime', session), [owner]);
  const bot = useMemo(() => (session: string) => recoveryStore(owner, 'agistack.bot', session), [owner]);
  return <AgentRecovery value={agent}><BotRecovery value={bot}>{children}</BotRecovery></AgentRecovery>;
}
