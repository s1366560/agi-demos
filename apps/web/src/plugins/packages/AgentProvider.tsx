import { usePackageBindings } from './composition';
import { PackageRecovery } from './RecoveryProvider';
import { GeneralSettingsContribution } from '@/host/settings/GeneralSettingsContributions';
import { TimelineSettings } from '@agistack/agent-runtime-ui/preferences';
import type { ReactNode } from 'react';
import type { ClientPluginProviderProps } from '@agistack/plugin-ui-sdk';
import { AttachmentUrlProvider } from '@agistack/ui-primitives';
import { AgentPortsProvider, type AgentPorts } from '@agistack/agent-runtime-ui/ports';
import { AgentRuntimeProvider } from '@agistack/agent-runtime-ui/provider';
import { useAgentWorkspace } from '@agistack/dev-workspace-ui/runtime';
import { useListSkills } from '@agistack/skills-rules-ui/provider';
import { ActiveModelSelector } from '@agistack/llm-router-ui/provider';
import { PlanReviewCard, ModeToggle, TodoDock, usePlan } from '@agistack/plan-todo-ui';
import { restoreStage } from '@/host/restoreStage';
import { AgiStackWsClient } from '@/services/httpBase';
import { useSessionExtensions } from './sessionExtensions';

const createSocket: AgentPorts['createSocket'] = (frame, status) => new AgiStackWsClient(frame, status);

export function AgentBindings({ children }: { children: ReactNode }) {
  const bindings = usePackageBindings();
  const useBoundPlan = bindings.plan?.usePlan ?? usePlan;
  const { plan, mode, todos, sdk, changeMode, applyDraftMode } = useBoundPlan();
  const Ports = bindings.agent?.AgentPortsProvider ?? AgentPortsProvider;
  const useWorkspace = bindings.workspace?.useAgentWorkspace ?? useAgentWorkspace;
  const ports: AgentPorts = {
    ...useSessionExtensions(),
    ...useWorkspace(),
    createSocket, restoreStage, listSkills: useListSkills(),
    mode, pendingApproval: plan?.status === 'pending_approval', todoCount: todos.length,
    applyDraftMode: sdk ? applyDraftMode : undefined,
    changeMode: sdk ? changeMode : undefined,
    PlanReviewCard: bindings.plan?.PlanReviewCard ?? PlanReviewCard,
    ModeToggle: bindings.plan?.ModeToggle ?? ModeToggle,
    TodoDock: bindings.plan?.TodoDock ?? TodoDock,
    ModelSelector: bindings.llm?.ActiveModelSelector ?? ActiveModelSelector,
  };
  return <Ports value={ports}>{children}</Ports>;
}

export function AgentProvider(props: ClientPluginProviderProps) {
  const { agent } = usePackageBindings();
  const Timeline = agent?.TimelineSettings ?? TimelineSettings;
  const Runtime = agent?.AgentRuntimeProvider ?? AgentRuntimeProvider;
  return <PackageRecovery sdk={props.sdk} Provider={agent?.RecoveryProvider}><AgentBindings>
    <AttachmentUrlProvider value={id => props.sdk.routes.url('/attachments/' + encodeURIComponent(id))}>
      <GeneralSettingsContribution section={<div data-plugin={props.sdk.pluginId} style={{ display: 'contents' }}><Timeline /></div>}>
        <Runtime {...props} />
      </GeneralSettingsContribution>
    </AttachmentUrlProvider>
  </AgentBindings></PackageRecovery>;
}
