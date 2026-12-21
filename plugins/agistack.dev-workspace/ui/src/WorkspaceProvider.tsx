import { commitWorkspaceSelection } from './selection';
import { useWorkspaceStore } from './activeWorkspace';
import { createContext, useContext, useEffect, useMemo } from 'react';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import type { WorkspaceReloadNotificationDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceReloadNotificationDto';
import { WorkspaceHealth } from './WorkspaceHealth';
import { useFeedbackCopy } from './feedback';
import { createWorkspaceClient, WORKSPACE_PLUGIN_ID } from './workspaceClient';
import { createWorkspaceStore, type WorkspaceStore } from './workspaceStore';

interface WorkspaceProviderProps extends ClientPluginProviderProps {
  store?: WorkspaceStore;
  /** Leased panels own tool errors. The page owns shared workspace metadata errors. */
  panel?: boolean;
  desktop?: {
    onWorkspacePicked?: (callback: (path: string, selected?:string[]) => void) => () => void;
    onFoldersAdded?: (callback: (paths: string[]) => void) => () => void;
  };
}

function createRuntime(sdk: PluginUiSdk, store = createWorkspaceStore()) {
  const client = createWorkspaceClient(sdk, store);
  let flight: Promise<WorkspaceInfoDto | null> | undefined;
  let generation = 0;

  function refresh() {
    const token = ++generation;
    flight = client.getWorkspaceInfo().then((info) => {
      if (generation === token) store.getState().setWorkspaceInfo(info);
      return store.getState().workspaceInfo;
    }).catch(() => {
      if (generation === token) store.getState().setWorkspaceInfo(null);
      return null;
    }).finally(() => {
      if (generation === token) flight = undefined;
    });
    return flight;
  }

  return {
    sdk, store, client, refresh,
    ensure: () => flight ?? Promise.resolve(store.getState().workspaceInfo ?? refresh()),
    dispose: () => {
      generation++;
      flight = undefined;
      store.getState().retire();
    },
    async reload() {
      const epoch = store.getState().epoch;
      try {
        await sdk.routes.fetch<WorkspaceReloadNotificationDto>('/workspace/reload', { method: 'POST' });
        if (epoch === store.getState().epoch) await refresh();
      } catch {
        if (epoch === store.getState().epoch) store.getState().setCheck(true);
      }
    },
  };
}

const Context = createContext<ReturnType<typeof createRuntime> | null>(null);
export const useWorkspaceRuntime = () => useContext(Context);

/** The workspace switcher can also be mounted without the host's provider tree. */
export function useWorkspaceSelection(sdk: PluginUiSdk) {
  const runtime = useWorkspaceRuntime();
  const store = useMemo(() => runtime?.store ?? createWorkspaceStore(), [runtime, sdk]);
  const client = useMemo(() => createWorkspaceClient(sdk, store), [sdk, store]);
  useEffect(() => {
    if (!runtime) return () => store.getState().retire();
  }, [runtime, store]);
  return { client, store };
}

export function WorkspaceProvider({
  sdk, hostRuntime, children, store, desktop, panel,
}: WorkspaceProviderProps) {
  const runtime = useMemo(() => createRuntime(sdk, store), [sdk, store]);
  useEffect(() => {
    const off = sdk.events.subscribe('workspace.switched', (frame) => {
      if (frame.source_plugin === WORKSPACE_PLUGIN_ID) void runtime.refresh();
    });
    void runtime.ensure();
    return () => {
      off();
      runtime.dispose();
    };
  }, [runtime, sdk]);

  useEffect(() => {
    let active = true;
    const visible = () => active && hostRuntime.isViewActive?.() !== false;
    const report = () => {
      if (active) runtime.store.getState().setCheck(true);
    };
    const picked = desktop?.onWorkspacePicked?.((path, selected) => {
      if (!visible() || !path) return;
      void runtime.ensure().then(async (current) => {
        if (!current || !visible()) return;
        await commitWorkspaceSelection(runtime.client, selected ?? [path], {
          mode:'workspace', revision:current.revision,
        });
      }).catch(report);
    });
    const added = desktop?.onFoldersAdded?.((paths) => {
      if (!visible() || !paths.length) return;
      void runtime.ensure().then(async (current) => {
        if (!current || !visible()) return;
        await commitWorkspaceSelection(runtime.client, paths, {
          mode:'add-folder', root:current.current_root, revision:current.revision,
          mounted:new Set(current.folders.length ? current.folders.map(f => f.path) : [current.current_root]),
        });
      }).catch(report);
    });
    return () => {
      active = false;
      picked?.();
      added?.();
    };
  }, [runtime, hostRuntime, sdk, desktop]);

  return <Context.Provider value={runtime}>
    {panel ? children :
      <WorkspaceHealth sdk={sdk} store={runtime.store} refresh={runtime.refresh}>{children}</WorkspaceHealth>}
  </Context.Provider>;
}

export function useWorkspaceRescan() {
  const runtime = useWorkspaceRuntime();
  const copy = useFeedbackCopy();
  return useMemo(() => runtime ? async () => {
    try {
      await runtime.sdk.routes.fetch<WorkspaceReloadNotificationDto>('/workspace/reload', { method: 'POST' });
    } catch {
      throw new Error(copy.rescan);
    }
    await runtime.refresh();
  } : undefined, [runtime, copy]);
}

export function MountedWorkspaceProvider(props: Omit<WorkspaceProviderProps, 'store'>) {
  return <WorkspaceProvider {...props} store={useWorkspaceStore} />;
}
