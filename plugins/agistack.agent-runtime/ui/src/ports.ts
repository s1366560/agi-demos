import type { SessionWorkspaceBindingDto } from '@agistack/plugin-contracts/generated/SessionWorkspaceBindingDto';
import type { SessionWorkspaceFolderDto } from '@agistack/plugin-contracts/generated/SessionWorkspaceFolderDto';
import type { SessionSummaryDto } from '@agistack/plugin-contracts/generated/SessionSummaryDto';
import type { CreateWorktreeRequest } from '@agistack/dev-workspace-contracts/generated/CreateWorktreeRequest';
import { createContext, useContext, type ComponentType } from 'react';
import type { ClientWireCommand } from '@agistack/plugin-contracts/generated/ClientWireCommand';
import type { ServerWireFrame } from '@agistack/plugin-contracts/generated/ServerWireFrame';
import type { SkillSummaryDto } from '@agistack/skills-rules-contracts/generated/SkillSummaryDto';
import type { WorkspaceFileEntryDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceFileEntryDto';

export interface SessionSocket {
  connect(): void;
  close(): void;
  /** Resolves only when the owning socket reports a successful write. */
  send(command: ClientWireCommand): boolean | Promise<boolean>;
}
export type WorkspaceDraft = Omit<SessionWorkspaceBindingDto, 'folders'> & {
  folders: Array<SessionWorkspaceFolderDto & Partial<Pick<CreateWorktreeRequest, 'mode' | 'base_ref' | 'dir_name'>>>;
};
export type DraftMode = 'execute' | 'plan';
type ModeProps = { draftMode?: DraftMode; onChangeExecutionMode?: (mode: 'execute' | 'plan') => void };
type Approval = (approved: boolean, feedback?: string) => void | Promise<void>;

export interface AgentPorts {
  readonly media?: {
    copyText(text:string): Promise<void>;
    download(path:string,name:string): Promise<void>;
  };
  readonly createSocket: (frame: (value: ServerWireFrame) => void, status: (online: boolean) => void) => SessionSocket;
  readonly restoreStage: <T>(stage: 'history' | 'workspace' | 'configuration' | 'sessions' | 'creation', work: Promise<T>) => Promise<T>;
  readonly workspace?: {
    ensureRoot(): Promise<string | null>;
    draft?(root?: string): WorkspaceDraft | null;
    restoreDraft?(selection: WorkspaceDraft): WorkspaceDraft;
    prepare?(selection: WorkspaceDraft): Promise<SessionWorkspaceBindingDto>;
    WorkspaceSelector?: ComponentType<{
      value: WorkspaceDraft | null;
      onChange(value: WorkspaceDraft): void;
      session: SessionSummaryDto | null;
      disabled: boolean;
      onCopy(value: WorkspaceDraft): void;
    }>;
    files(params: URLSearchParams, draft?: WorkspaceDraft | null): Promise<WorkspaceFileEntryDto[]>;
    reload(): Promise<void>;
  };
  readonly defaultWorkspaceRoot: string | null;
  readonly workspaceRevision?: number;
  readonly skillsRevision?: number;
  readonly listSkills: (session: string | null, draft?: WorkspaceDraft | null) => Promise<SkillSummaryDto[]>;
  readonly refreshByTool: ReadonlyMap<string, (id: string) => Promise<void>>;
  readonly onResume: (listener: (id: string) => void) => () => void;
  readonly mode: string;
  readonly pendingApproval: boolean;
  readonly todoCount: number;
  readonly changeMode?: ModeProps['onChangeExecutionMode'];
  readonly applyDraftMode?: (id: string, mode: DraftMode) => Promise<void>;
  readonly ModeToggle: ComponentType<ModeProps>;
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
