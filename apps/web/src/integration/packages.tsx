// Source fixtures for isolated component tests. Production obtains these
// namespaces from loadClientEntry after checking the active boot graph.
import type { ComponentProps, ReactNode } from 'react';
import * as agent from '@agistack/agent-runtime-ui';
import * as bot from '@agistack/bot-ui';
import * as workspace from '@agistack/dev-workspace-ui';
import * as plan from '@agistack/plan-todo-ui';
import * as llm from '@agistack/llm-router-ui';
import * as mcp from '@agistack/mcp-ui';
import * as deliverables from '@agistack/deliverables-ui';
import * as workflows from '@agistack/workflows-ui';
import * as skills from '@agistack/skills-rules-ui';
import { PackageBindings } from '@/plugins/packages/composition';
import { AgentBindings as AgentPorts } from '@/plugins/packages/AgentProvider';
import { WorkspaceBindings as WorkspacePorts } from '@/plugins/packages/WorkspaceProvider';
import { createPluginUiSdk as createSdk } from '@/host/PluginUiSdk';

export const packages = {
  agent, bot, workspace, llm, mcp, deliverables, plan, skills, workflows,
  messages: {
    'agistack.agent-runtime': agent.agistackUi.translations,
    'agistack.dev-workspace': workspace.agistackUi.translations,
    'agistack.plan-todo': plan.agistackUi.translations,
    'agistack.llm-router': llm.agistackUi.translations,
    'agistack.deliverables': deliverables.agistackUi.translations,
  },
};
export const createPluginUiSdk: typeof createSdk = (id, options) => createSdk(id, {
  getMessages: () => packages.messages,
  sources: { session: agent.activeSession, workspace: workspace.workspaceScope }, ...options,
});

export function AgentBindings({ children }: { children: ReactNode }) {
  return <PackageBindings value={packages}><AgentPorts>{children}</AgentPorts></PackageBindings>;
}

export function WorkspaceBindings(props: ComponentProps<typeof WorkspacePorts>) {
  return <PackageBindings value={packages}><WorkspacePorts {...props} /></PackageBindings>;
}
