import { useLayoutEffect } from 'react';
import type { PluginNotice, PluginUiSdk } from '@agistack/plugin-ui-sdk';

const id = 'agistack.skills-rules';
const issue = 'skills-workspace';
const diagnostics = 'x-agistack-skills-scan';
type Owner = {
  open: () => void;
  generation: number | undefined;
  writing?: Promise<unknown>;
  edit?: symbol;
  raised?: symbol;
};
// A settings editor gets a private settings reader, but shares the page's
// publication channel. No frame, guest callback or payload is retained here.
const pages = new WeakMap<PluginUiSdk['ui'],Owner>();

export function useSkillsPage(sdk: PluginUiSdk | undefined, open: (category:string)=>void) {
  useLayoutEffect(() => {
    if (!sdk?.execution || sdk.pluginId !== id) return;
    const owner: Owner = {
      open: () => open('section:' + id),
      generation: sdk.scope.getSnapshot().workspaceGeneration,
    };
    pages.set(sdk.ui,owner);
    const stop = sdk.scope.subscribe(() => {
      const next = sdk.scope.getSnapshot().workspaceGeneration;
      if (next === owner.generation) return;
      if (owner.raised) sdk.ui.withdrawNotice?.(issue,'removed');
      owner.raised = owner.writing = undefined;
      owner.generation = next;
    });
    return () => {
      stop();
      pages.delete(sdk.ui);
    };
  }, [sdk,open]);
}

export function skillsFrame(sdk:PluginUiSdk, surface:string, name:string, signal:AbortSignal) {
  const slot = surface === 'slot' && name === 'SkillsPanel';
  if (sdk.pluginId !== id || (!slot && !(surface === 'settings' && name === 'skills'))) return;
  const owner = pages.get(sdk.ui);
  const current = (generation:number | undefined) => owner && pages.get(sdk.ui) === owner && owner.generation === generation;
  const publish = (notice: PluginNotice) => {
    if (!owner || notice.id !== issue || !current(owner.generation) || notice.action?.id !== 'open_record') return false;
    owner.raised = Symbol();
    // Only a live workspace slot owns local feedback on the MCP page.
    // A settings write may finish after its editor has closed over that page.
    sdk.ui.publishNotice?.({...notice,viewId:slot ? 'agistack.mcp:mcp' : undefined,
      suppressWhenVisible:slot && !signal.aborted, action:{...notice.action,run:owner.open}});
    return true;
  };
  const resolve = () => {
    if (!owner?.raised || !current(owner.generation)) return;
    owner.raised = undefined;
    sdk.ui.withdrawNotice?.(issue,'resolved');
  };
  // Reopening either surface waits for a submitted edit. Closing the frame
  // must neither abort that edit nor lose an unconfirmed outcome.
  async function write<T>(run:()=>Promise<T>) {
    if (!owner) return run();
    if (owner.writing || owner.raised || !current(owner.generation)) throw Error('Refresh skills first');
    const generation = owner.generation;
    owner.edit = Symbol();
    const writing = Promise.resolve().then(() => {
      if (!current(generation)) throw Error('Workspace changed');
      return run();
    });
    owner.writing = writing;
    try {
      return await writing;
    } catch (error) {
      if (current(generation)) publish({
        id:issue,title:sdk.ui.translate('notice.checkChange'),suppressWhenVisible:true,
        action:{id:'open_record',label:sdk.ui.translate('settings.title'),run:owner.open},
      });
      throw error;
    } finally {
      if (owner.writing === writing) owner.writing = undefined;
    }
  }
  let scanning: {
    generation?: number; edit?: symbol; controller: AbortController;
    result: Promise<{ data: unknown; scan: string | null }>;
  } | undefined;
  let skills: symbol | undefined;
  let rules: symbol | undefined;
  async function read<T>(part:'skills'|'rules', run:()=>Promise<T>) {
    const generation = owner?.generation;
    if (owner?.writing) await owner.writing.catch(()=>{});
    signal.throwIfAborted();
    if (owner && !current(generation)) throw Error('Workspace changed');
    const raised = owner?.raised;
    const value = await run();
    if (raised && current(generation) && owner?.raised === raised && !signal.aborted) {
      if (part === 'skills') skills = raised;
      else rules = raised;
      if (skills === raised && rules === raised) resolve();
    }
    return value;
  }
  const fetch: PluginUiSdk['routes']['fetch'] = <T>(path:string,init?:RequestInit) => {
    if ((init?.method === 'PUT' && path.startsWith('/skills/')) || (path === '/reload' && init?.method === 'POST')) {
      return write(() => sdk.routes.fetch<T>(path,{...init,signal:undefined}));
    }
    const request = () => sdk.routes.fetch<T>(path,init);
    return path === '/rules' && init?.method === 'GET' ? read('rules',request) : request();
  };
  return {
    slot, publish, write,
    routes:{...sdk.routes,fetch},
    scan() {
      // A restored editor may request a scan just as the host publishes its
      // initial workspace. Share the read only within the same edit and scope.
      const generation = owner?.generation;
      const edit = owner?.edit;
      if (scanning && scanning.generation === generation && scanning.edit === edit) return scanning.result;
      scanning?.controller.abort();
      const controller = new AbortController();
      const active = AbortSignal.any([signal, controller.signal]);
      const result = read('skills',async () => {
        if (!sdk.routes.fetchWithHeaders) throw Error('Skills scan unavailable');
        return sdk.routes.fetchWithHeaders('/skills',{signal:active,redirect:'error'});
      }).then(response => {
        active.throwIfAborted();
        if (owner && (!current(generation) || owner.edit !== edit)) throw new DOMException('Stale scan','AbortError');
        return { data:response.data, scan:response.headers.get(diagnostics) };
      }).finally(() => { if (scanning?.controller === controller) scanning = undefined; });
      scanning = {generation, edit, controller, result};
      return result;
    },
  };
}
