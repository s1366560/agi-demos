import { commitWorkspaceSelection } from './selection';
import { useWorkspaceStore } from './activeWorkspace';
import { createContext, useContext, useEffect, useMemo } from 'react';
import type { ClientPluginProviderProps, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { WorkspaceInfoDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceInfoDto';
import type { WorkspaceReloadNotificationDto } from '@agistack/dev-workspace-contracts/generated/WorkspaceReloadNotificationDto';
import { folderBasename } from './workspaceUtils';
import { createWorkspaceClient, WORKSPACE_PLUGIN_ID } from './workspaceClient';
import { createWorkspaceStore, type WorkspaceStore } from './workspaceStore';

interface WorkspaceProviderProps extends ClientPluginProviderProps {
  store?: WorkspaceStore;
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
      try {
        await sdk.routes.fetch<WorkspaceReloadNotificationDto>('/workspace/reload', { method: 'POST' });
        await refresh();
        sdk.ui.notify('Workspace reloaded');
      } catch (error) {
        sdk.ui.notify(String(error));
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
  sdk, hostRuntime, children, store, desktop,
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
    const report = (error: unknown) => {
      if (visible()) sdk.ui.notify(String(error));
    };
    const picked = desktop?.onWorkspacePicked?.((path, selected) => {
      if (!visible() || !path) return;
      void runtime.ensure().then(async (current) => {
        if (!current || !visible()) return;
        const result = await commitWorkspaceSelection(runtime.client, selected ?? [path], {
          mode:'workspace', revision:current.revision,
        });
        if (result && visible()) sdk.ui.notify(folderBasename(result.info.current_root));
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

  return <Context.Provider value={runtime}>{children}</Context.Provider>;
}

export function useWorkspaceRescan() {
  const runtime = useWorkspaceRuntime();
  return useMemo(() => runtime ? async () => {
    await runtime.sdk.routes.fetch<WorkspaceReloadNotificationDto>('/workspace/reload', { method: 'POST' });
    await runtime.refresh();
  } : undefined, [runtime]);
}

export function MountedWorkspaceProvider(props: Omit<WorkspaceProviderProps, 'store'>) {
  return <WorkspaceProvider {...props} store={useWorkspaceStore} />;
}
