import { create } from 'zustand';

interface PageMcpApp {
  id: string;
  ui_metadata?: Record<string, unknown>;
  tool_name?: string;
  server_name?: string;
  [key: string]: unknown;
}

/** Page-local MCP app cache. The signed page does not read the host store. */
export const useMCPAppStore = create<{
  apps: Record<string, PageMcpApp>;
  htmlByUri: Record<string, string>;
  cacheHtmlByUri: (uri: string, html: string) => void;
  invalidateResource: (appId: string) => void;
  addApp: (app: PageMcpApp) => void;
}>((set) => ({
  apps: {},
  htmlByUri: {},
  cacheHtmlByUri: (uri, html) =>
    set((state) => ({ htmlByUri: { ...state.htmlByUri, [uri]: html } })),
  invalidateResource: (appId) =>
    set((state) => {
      const htmlByUri = { ...state.htmlByUri };
      delete htmlByUri[appId];
      return { htmlByUri };
    }),
  addApp: (app) => set((state) => ({ apps: { ...state.apps, [app.id]: app } })),
}));
