import { createElement, useLayoutEffect, useMemo, type Dispatch } from 'react';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import type { Bindings } from './composition';

type Plan = NonNullable<Bindings['plan']>;
export type PlanPorts = Pick<AgentPorts, 'mode' | 'pendingApproval' | 'todoCount' | 'applyDraftMode' |
  'changeMode' | 'onResume' | 'refreshByTool'> & { module: Plan };

// Session leases can rotate without remounting the socket or composer. Invoke
// each session module's hooks in a sibling whose lifetime matches that lease.
export function PlanBridge({ module, publish }: { module: Plan; publish: Dispatch<PlanPorts | undefined> }) {
  return 'usePorts' in module
    ? createElement(ControllerBridge,{module,publish})
    : createElement(LocalBridge,{module,publish});
}

type Publish = Dispatch<PlanPorts|undefined>;
function ControllerBridge({module,publish}:{module:Extract<Plan,{usePorts:unknown}>;publish:Publish}) {
  const ports = module.usePorts();
  useLayoutEffect(() => {
    publish(ports ? {module,...ports} : undefined);
    return () => publish(undefined);
  },[module,publish,ports]);
  return null;
}

function LocalBridge({module,publish}:{module:Extract<Plan,{usePlan:unknown}>;publish:Publish}) {
  const {plan,pendingApproval,mode,todos,sdk,changeMode,applyDraftMode} = module.usePlan();
  const {refresh,onResume} = module.usePlanHydration();
  const pending = pendingApproval ?? plan?.status === 'pending_approval';
  useLayoutEffect(()=>{
    publish({module,mode,pendingApproval:pending,todoCount:todos.length,
    applyDraftMode:sdk ? applyDraftMode : undefined,changeMode:sdk ? changeMode : undefined,
    refreshByTool:refresh,onResume});
    return () => publish(undefined);
  },[module,publish,mode,pending,todos.length,sdk,changeMode,applyDraftMode,refresh,onResume]);
  return null;
}

export function useSessionExtensions(plan: PlanPorts | undefined, deliverables: Bindings['deliverables']) {
  const refresh = plan?.refreshByTool;
  const changes = deliverables?.useDeliverablesHydration();
  return useMemo(() => new Map([...(refresh ?? []), ...(changes ?? [])]), [refresh, changes]);
}
