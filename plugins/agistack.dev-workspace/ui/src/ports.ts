import { createContext, useContext, type ComponentType } from 'react';
import type { TerminalClientFrame } from '@agistack/plugin-contracts/generated/TerminalClientFrame';
import type { TerminalServerFrame } from '@agistack/plugin-contracts/generated/TerminalServerFrame';
import type { ConnectExecdRequest } from '@agistack/mcp-contracts/generated/ConnectExecdRequest';
import type { McpServerSummaryDto } from '@agistack/mcp-contracts/generated/McpServerSummaryDto';
import type { SessionSummaryDto } from '@agistack/plugin-contracts/generated/SessionSummaryDto';
import type { SessionSearchHitDto } from '@agistack/plugin-contracts/generated/SessionSearchHitDto';
import type { createFileClient } from './fileClient';

export interface SessionNavigation {
  readonly SessionMenu: ComponentType<{ id: string }>;
  readonly sessions: readonly string[];
  readonly sessionSummaries: Readonly<Record<string, SessionSummaryDto>>;
  readonly activeSessionId: string | null;
  search(query: string): Promise<SessionSearchHitDto[]>;
  handleNewSession(root?: string): Promise<void>;
  selectAndHydrate(id: string): Promise<void>;
}

export interface TerminalSocket {
  connect(): void;
  send(frame: TerminalClientFrame): void;
  close(): void;
}

export interface WorkspacePorts {
  readonly sessionWorkspace?: Pick<SessionSummaryDto,'session_id' | 'workspace_root' | 'workspace_binding'>;
  readonly files: ReturnType<typeof createFileClient>;
  readonly terminal: (id: string, receive: (frame: TerminalServerFrame) => void,
    status: (connected: boolean) => void, sessionId: string | null) => TerminalSocket;
  readonly mcp: {
    execdModes(): Promise<string[]>;
    mountExecd(request: ConnectExecdRequest): Promise<Pick<McpServerSummaryDto, 'name' | 'tool_count'>>;
  } | null;
  readonly pickWorkspace?: () => Promise<string | null>;
  readonly pickWorkspaceFolders?: () => Promise<string[]>;
  readonly copyPath?: (path: string) => Promise<void>;
  readonly openPathInApp?: (path: string, application?: string) => Promise<boolean>;
  readonly openFolder: (session: string, path: string, title: string) => void;
}

const Context = createContext<WorkspacePorts | null>(null);
export const WorkspacePortsProvider = Context.Provider;
export function useWorkspacePorts() {
  const ports = useContext(Context);
  if (!ports) throw new Error('Workspace provider is unavailable');
  return ports;
}
