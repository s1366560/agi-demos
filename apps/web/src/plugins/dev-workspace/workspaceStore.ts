import { create } from 'zustand';

import { normalizeWorkspaceInfo } from '@/components/workspace/workspaceUtils';
import type { WorkspaceInfoDto } from '@/generated/WorkspaceInfoDto';

interface WorkspaceState {
  epoch: number;
  retire: () => void;
  workspaceInfo: WorkspaceInfoDto | null;
  setWorkspaceInfo: (info: WorkspaceInfoDto | null) => void;
}

export const useWorkspaceStore = create<WorkspaceState>((set) => ({
  epoch: 0,
  retire: () => set((s) => ({ epoch: s.epoch + 1, workspaceInfo: null })),
  workspaceInfo: null,
  setWorkspaceInfo: (next) =>
    set((current) => {
      const revision = current.workspaceInfo?.revision;
      if (next && revision != null && (next.revision == null || next.revision < revision)) {
        return current;
      }
      return { workspaceInfo: next ? normalizeWorkspaceInfo(next) : null };
    }),
}));
