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
import { PlanReviewCard, ModeToggle, PlanChip, TodoDock, usePlan } from '@agistack/plan-todo-ui';
import { restoreStage } from '@/host/restoreStage';
import { AgiStackWsClient } from '@/services/httpBase';
import { useSessionExtensions } from './sessionExtensions';

const createSocket: AgentPorts['createSocket'] = (frame, status) => new AgiStackWsClient(frame, status);

export function AgentBindings({ children }: { children: ReactNode }) {
  const { plan, mode, todos, sdk, changeMode } = usePlan();
  const ports: AgentPorts = {
    ...useSessionExtensions(),
    ...useAgentWorkspace(),
    createSocket, restoreStage, listSkills: useListSkills(),
    mode, pendingApproval: plan?.status === 'pending_approval', todoCount: todos.length,
    changeMode: sdk ? changeMode : undefined,
    PlanReviewCard, ModeToggle, PlanChip, TodoDock, ModelSelector: ActiveModelSelector,
  };
  return <AgentPortsProvider value={ports}>{children}</AgentPortsProvider>;
}

export function AgentProvider(props: ClientPluginProviderProps) {
  return <AgentBindings>
    <AttachmentUrlProvider value={id => props.sdk.routes.url('/attachments/' + encodeURIComponent(id))}>
      <GeneralSettingsContribution section={<TimelineSettings />}>
        <AgentRuntimeProvider {...props} />
      </GeneralSettingsContribution>
    </AttachmentUrlProvider>
  </AgentBindings>;
}
