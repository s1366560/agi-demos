import { Suspense, useState, type ReactNode } from 'react';
import type { ClientPluginProviderProps } from '@agistack/plugin-ui-sdk';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import { AttachmentUrlProvider } from '@agistack/ui-primitives';
import { GeneralSettingsContribution } from '@/host/settings/GeneralSettingsContributions';
import { SlotEntryBoundary } from '@/slots/SlotRegistry';
import { restoreStage } from '@/host/restoreStage';
import { AgiStackWsClient } from '@/services/httpBase';
import { usePackageBindings } from './composition';
import { PackageRecovery } from './RecoveryProvider';
import { PlanBridge, type PlanPorts, useSessionExtensions } from './sessionExtensions';

const createSocket: AgentPorts['createSocket'] = (frame, status) => new AgiStackWsClient(frame, status);
const noSkills = async () => [];
const noResume = () => () => {};
const Hidden = () => null;

const ModelSelector: AgentPorts['ModelSelector'] = props => {
  const { llm, embedded } = usePackageBindings();
  if (!llm) return null;
  const { ActiveModelSelector: Selector, LlmProvider: Provider } = llm;
  if (!embedded) return <Selector {...props} />;
  return <SlotEntryBoundary key={embedded.sdk.execution?.id} entryId={embedded.sdk.pluginId}
    onAbdicate={() => embedded.hostRuntime.notify('Model UI unavailable')} fallback={null}>
    <Suspense fallback={null}>
      <Provider {...embedded}><Selector {...props} /></Provider>
    </Suspense>
  </SlotEntryBoundary>;
};

export function AgentBindings({ children }: { children: ReactNode }) {
  const { agent, plan, skills, workspace, deliverables } = usePackageBindings();
  // A legacy Agent restarts its socket when refreshByTool changes. If Plan
  // is already present, wait for its first layout effect before mounting
  // Agent. Later lease changes publish undefined and must keep chat mounted.
  const [state, publish] = useState<PlanPorts | null | undefined>(plan ? null : undefined);
  const current = state && state.module === plan ? state : undefined;
  const refreshByTool = useSessionExtensions(current, deliverables);
  const listSkills = skills?.useListSkills() ?? noSkills;
  const skillsRevision = skills?.useSkillsRevision?.() ?? 0;
  const selection = workspace?.useAgentWorkspace();
  if (!agent) return children;
  const ports: AgentPorts = {
    defaultWorkspaceRoot: null, ...selection, refreshByTool, listSkills, skillsRevision,
    createSocket, restoreStage, onResume: current?.onResume ?? noResume,
    mode: current?.mode ?? 'unknown', pendingApproval: !!current?.pendingApproval,
    todoCount: current?.todoCount ?? 0,
    applyDraftMode: current?.applyDraftMode, changeMode: current?.changeMode,
    PlanReviewCard: plan?.PlanReviewCard ?? Hidden,
    ModeToggle: plan?.ModeToggle ?? Hidden,
    TodoDock: plan?.TodoDock ?? Hidden,
    ModelSelector,
  };
  return <>
    {plan && <PlanBridge module={plan} publish={publish} />}
    {state !== null && <agent.AgentPortsProvider value={ports}>{children}</agent.AgentPortsProvider>}
  </>;
}

export function AgentProvider(props: ClientPluginProviderProps) {
  const { agent } = usePackageBindings();
  if (!agent) return props.children;
  return <PackageRecovery sdk={props.sdk} Provider={agent.RecoveryProvider}><AgentBindings>
    <AttachmentUrlProvider value={id => props.sdk.routes.url('/attachments/' + encodeURIComponent(id))}>
      <GeneralSettingsContribution section={<div data-plugin={props.sdk.pluginId} style={{ display: 'contents' }}><agent.TimelineSettings /></div>}>
        <agent.AgentRuntimeProvider {...props} />
      </GeneralSettingsContribution>
    </AttachmentUrlProvider>
  </AgentBindings></PackageRecovery>;
}
