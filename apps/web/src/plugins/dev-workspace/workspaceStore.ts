import { createWorkspaceStore } from '@agistack/dev-workspace-ui/runtime';

// The shell owns one mounted workspace shared by its file, terminal and session surfaces.
export const useWorkspaceStore = createWorkspaceStore();
