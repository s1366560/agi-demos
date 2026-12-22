import { useEffect, useLayoutEffect, useRef, useState } from 'react';
import type { PluginUiSdk, RightbarLayoutProps } from '@agistack/plugin-ui-sdk';
import { guideId, type Layout, type Region } from './layout';
import type { Copy } from './locale';
import type { DockModel } from './model';
import { savePreferences, storeLayout, type Preferences } from './storage';

type Part = 'layout' | 'preferences';
type Visible = { right:boolean; bottom:boolean };

function useNotice(sdk:PluginUiSdk, session:string|null, id:string, title:string|undefined,
  inline:boolean, label:string, open:()=>void) {
  const updated = useRef(open);
  const active = useRef(false);
  useLayoutEffect(()=>{ updated.current = open; },[open]);
  useLayoutEffect(()=>()=> {
    if (active.current) sdk.ui.withdrawNotice?.(id,'removed');
    active.current = false;
  },[sdk,session,id]);
  useLayoutEffect(()=>{
    if (!sdk?.ui?.publishNotice) return;
    if (!title) {
      if (active.current) sdk.ui.withdrawNotice?.(id,'resolved');
      active.current = false;
      return;
    }
    active.current = true;
    let live = true;
    sdk.ui.publishNotice({id,title,sessionId:session ?? undefined,inline,
      action:{ id: 'open_record', label,run:()=>{ if (live) updated.current(); }}});
    return ()=>{ live = false; };
  },[sdk,id,session,title,inline,label]);
}

export function useLayoutIssues(sdk:PluginUiSdk, port:RightbarLayoutProps, model:DockModel,
  layout:Layout, prefs:Preferences, show:Visible, mobile:boolean, copy:Copy) {
  const { storageKey, sessionId, persisted } = port;
  const [editing, edit] = useState<Region>();
  const [switching, setSwitching] = useState<'pending'|'failed'>();
  const [unsaved, setUnsaved] = useState({layout:false,preferences:false});
  const [saving, setSaving] = useState(false);
  const issued = useRef({layout:0,preferences:0,switching:0});
  const previous = useRef({layout,prefs});
  const skip = useRef<Layout | undefined>(undefined);
  const save = async (part:Part) => {
    const version = ++issued.current[part];
    const ok = await (part === 'layout'
      ? storeLayout(storageKey,sessionId,layout,persisted?.saveLayout)
      : savePreferences(storageKey,prefs,persisted?.savePreferences));
    if (version !== issued.current[part]) return;
    setUnsaved(old => old[part] === !ok ? old : {...old,[part]:!ok});
  };
  useEffect(()=>{
    if (previous.current.layout !== layout && skip.current !== layout) void save('layout');
    if (previous.current.prefs !== prefs) void save('preferences');
    previous.current = {layout,prefs};
  },[layout,prefs]);
  useLayoutEffect(()=>()=> {
    issued.current.layout++;
    issued.current.preferences++;
    issued.current.switching++;
  },[sdk,sessionId,storageKey]);

  const open = () => {
    // Opening a notification is navigation only. It must not replay a write.
    model.guide('right');
    skip.current = model.snapshot();
    edit('right');
  };
  const inline = !!editing && show[editing] && (layout[editing].active === guideId(editing)
    || (!mobile && layout[editing].side === guideId(editing)));
  const dirty = unsaved.layout || unsaved.preferences;
  useNotice(sdk,sessionId,'layout-save',dirty ? copy.unsaved : undefined,inline,copy.check,open);
  useNotice(sdk,sessionId,'layout-switch',switching === 'failed' ? copy.failed : undefined,inline,copy.check,open);

  return {
    editing, edit, switching, dirty, saving,
    saveAgain: async () => {
      if (saving) return;
      setSaving(true);
      await Promise.all((['layout','preferences'] as const).filter(part=>unsaved[part]).map(save));
      setSaving(false);
    },
    usePublished: async () => {
      if (switching === 'pending' || !port.usePublishedLayout || layout.tabs.length) return;
      const epoch = ++issued.current.switching;
      setSwitching('pending');
      try {
        await port.usePublishedLayout();
        if (issued.current.switching === epoch) setSwitching(undefined);
      } catch {
        if (issued.current.switching === epoch) setSwitching('failed');
      }
    },
  };
}
