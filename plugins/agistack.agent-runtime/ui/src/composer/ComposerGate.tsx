import type { ReactNode } from 'react';
import { useAgentPorts } from '../ports';

export function ComposerGate({ children }: { children: ReactNode }) {
  const { TodoDock } = useAgentPorts();
  return (
    <div className="composer-gate-wrap" data-testid="hitl-takeover-gate">
      <TodoDock />
      {children}
    </div>
  );
}
