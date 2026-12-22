import { useState, type ReactNode } from 'react';
import type { ClientPluginProviderProps } from '@agistack/plugin-ui-sdk';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import { AttachmentUrlProvider } from '@agistack/ui-primitives';
import { ModelSelector } from '@/plugins/packages/AgentProvider';
import { GeneralSettingsContribution } from '@/host/settings/GeneralSettingsContributions';
import { restoreStage } from '@/host/restoreStage';
import { AgiStackWsClient } from '@/services/httpBase';
import { usePackageBindings } from '@/plugins/packages/composition';
import { useSkillsCommands } from '@/plugins/packages/SkillsCommands';
import { PackageRecovery } from '@/plugins/packages/RecoveryProvider';
import { PlanBridge, type PlanPorts, useSessionExtensions } from '@/plugins/packages/sessionExtensions';

const createSocket: AgentPorts['createSocket'] = (frame, status) => new AgiStackWsClient(frame, status);
const noResume = () => () => {};
const Hidden = () => null;

export function AgentBindings({ children }: { children: ReactNode }) {
  const { agent, plan, skillsSdk, pages, workspace, deliverables } = usePackageBindings();
  // A legacy Agent restarts its socket when refreshByTool changes. If Plan
  // is already present, wait for its first layout effect before mounting
  // Agent. Later lease changes publish undefined and must keep chat mounted.
  const [state, publish] = useState<PlanPorts | null | undefined>(plan ? null : undefined);
  const current = state && state.module === plan ? state : undefined;
  const refreshByTool = useSessionExtensions(current, deliverables);
  const { listSkills, skillsRevision } = useSkillsCommands(skillsSdk, pages?.get('agistack.skills-rules'));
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

import type { ClientPluginViewProps } from '@agistack/plugin-ui-sdk';
export function SessionSidebar({ sdk, host }: ClientPluginViewProps) {
  // The workspace provider encloses this widget whenever its package is available.
  const { agent, workspace } = usePackageBindings();
  if (!agent) return null;
  const navigation = agent.useSessionNavigation(sdk);
  const runtime = workspace?.useWorkspaceRuntime();
  return workspace && runtime ? <div data-plugin="agistack.dev-workspace" style={{ display: 'contents' }}>
    <workspace.WorkspaceTreeSidebar navigation={navigation} host={host} />
  </div> : <agent.SessionNavigator
    sdk={sdk} actions={navigation} openChat={() => host.onNavigateView('agistack.agent-runtime:chat')} />;
}
