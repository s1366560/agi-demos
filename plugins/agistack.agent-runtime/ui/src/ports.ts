import { createContext, useContext, type ComponentType } from 'react';
import type { ClientWireCommand } from '@agistack/plugin-contracts/generated/ClientWireCommand';
import type { ServerWireFrame } from '@agistack/plugin-contracts/generated/ServerWireFrame';
import type { SkillSummaryDto } from '@agistack/skills-rules-contracts/generated/SkillSummaryDto';
import type { WorkspaceFileEntryDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFileEntryDto';

export interface SessionSocket {
  connect(): void;
  close(): void;
  send(command: ClientWireCommand): boolean;
}
type ModeProps = { onChangeExecutionMode?: (mode: 'execute' | 'plan') => void };
type Approval = (approved: boolean, feedback?: string) => void | Promise<void>;

export interface AgentPorts {
  readonly createSocket: (frame: (value: ServerWireFrame) => void, status: (online: boolean) => void) => SessionSocket;
  readonly restoreStage: <T>(stage: 'history' | 'workspace' | 'configuration' | 'sessions' | 'creation', work: Promise<T>) => Promise<T>;
  readonly workspace?: {
    ensureRoot(): Promise<string | null>;
    files(params: URLSearchParams): Promise<WorkspaceFileEntryDto[]>;
    reload(): Promise<void>;
  };
  readonly defaultWorkspaceRoot: string | null;
  readonly workspaceRevision?: number;
  readonly listSkills: (session: string | null) => Promise<SkillSummaryDto[]>;
  readonly refreshByTool: ReadonlyMap<string, (id: string) => Promise<void>>;
  readonly onResume: (listener: (id: string) => void) => () => void;
  readonly mode: string;
  readonly pendingApproval: boolean;
  readonly todoCount: number;
  readonly changeMode?: ModeProps['onChangeExecutionMode'];
  readonly ModeToggle: ComponentType<ModeProps>;
  readonly PlanChip: ComponentType<ModeProps>;
  readonly PlanReviewCard: ComponentType<{ onApprovePlan?: Approval }>;
  readonly TodoDock: ComponentType;
  readonly ModelSelector: ComponentType<{ onOpenModelsSettings?: () => void }>;
}

const Ports = createContext<AgentPorts | null>(null);
export const AgentPortsProvider = Ports.Provider;

export function useAgentPorts() {
  const ports = useContext(Ports);
  if (!ports) throw new Error('Agent runtime requires a session transport');
  return ports;
}
