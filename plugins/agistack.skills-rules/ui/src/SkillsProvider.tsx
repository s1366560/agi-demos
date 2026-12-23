import type { SessionWorkspaceBindingDto } from '@agistack/plugin-contracts/generated/SessionWorkspaceBindingDto';
import { createContext, useCallback, useContext, useEffect, useLayoutEffect, useMemo, useState } from 'react';

import type { SkillSummaryDto } from '@agistack/skills-rules-contracts/generated/SkillSummaryDto';
import { usePluginScope, type ClientPluginProviderProps, type PluginUiSdk } from '@agistack/plugin-ui-sdk';

type Issue = 'toggle' | 'rescan' | 'read';
const messages = {
  en: {
    read: 'Could not load skills and project rules.',
    toggle: 'Skill change unconfirmed. Refresh to check the current state before changing it again.',
    rescan: 'Workspace rescan unconfirmed. Refresh to check the current state before scanning again.',
    open: 'View skills', refresh: 'Refresh',
  },
  zh: {
    read: '无法读取技能和项目规则。',
    toggle: '技能切换结果尚未确认。请先刷新并核对状态，再进行更改。',
    rescan: '工作区重新扫描结果尚未确认。请先刷新并核对状态，再重新扫描。',
    open: '查看技能', refresh: '刷新',
  },
};
const viewId = 'agistack.mcp:mcp';
const noticeId = 'skills-workspace';
type Owner = {
  sdk: PluginUiSdk;
  active: boolean;
  raised: boolean;
  reading?: symbol;
  writing?: Promise<boolean>;
};
const Context = createContext<{
  owner: Owner;
  zh: boolean;
  text: typeof messages.en;
  issue?: Issue;
  skillsRevision: number;
  report: (issue?: Issue) => void;
} | null>(null);
export const useSkillWorkspace = () => useContext(Context);
export const useSkillRoutes = () => useSkillWorkspace()?.owner.sdk.routes ?? null;
export const useSkillsRevision = () => useSkillWorkspace()?.skillsRevision ?? 0;

export function useListSkills() {
  const routes = useSkillRoutes();
  return useCallback((sessionId: string | null, draft?: SessionWorkspaceBindingDto | null) => {
    if (!sessionId && draft === null) {
      return routes?.fetch<SkillSummaryDto[]>('/skills?workspace=none') ?? Promise.resolve([]);
    }
    if (!sessionId && draft) {
      const folders = draft.folders.filter(f => !('mode' in f && f.mode));
      if (!folders.length) {
        return routes?.fetch<SkillSummaryDto[]>('/skills?workspace=none') ?? Promise.resolve([]);
      }
      const query = new URLSearchParams({selection: JSON.stringify({...draft,folders})});
      return routes?.fetch<SkillSummaryDto[]>('/skills?' + query) ?? Promise.resolve([]);
    }
    const query = sessionId ? '?' + new URLSearchParams({ session_id: sessionId }) : '';
    return routes?.fetch<SkillSummaryDto[]>('/skills' + query) ?? Promise.resolve([]);
  }, [routes]);
}

export function SkillsProvider({ sdk, children }: ClientPluginProviderProps) {
  const { locale, workspaceGeneration: generation } = usePluginScope(sdk);
  const [failure, setFailure] = useState<{owner: Owner; issue: Issue}>();
  const [skillsRevision, setSkillsRevision] = useState(0);
  const owner = useMemo<Owner>(() => ({ sdk, active: false, raised: false }), [sdk, generation]);
  const issue = failure?.owner === owner ? failure.issue : undefined;
  const zh = locale.startsWith('zh');
  const text = zh ? messages.zh : messages.en;
  const report = useCallback((next?: Issue) => {
    if (!owner.active || sdk.scope.getSnapshot().workspaceGeneration !== generation) return;
    if (!next && owner.raised) {
      owner.raised = false;
      sdk.ui.withdrawNotice?.(noticeId, 'resolved');
    }
    if (next) owner.raised = true;
    setFailure(prev => {
      if (next === 'read' && prev?.owner === owner) return prev;
      return next ? {owner, issue: next} : undefined;
    });
  }, [owner, sdk, generation]);

  // Subscribe to backend `skills.changed` events (watcher, toggles, edits, reloads)
  // so `/` autocomplete and the Settings Skill Workbench refresh without restart.
  useEffect(() => {
    if (typeof sdk.events?.subscribe !== 'function') return undefined;
    try {
      return sdk.events.subscribe('skills.changed', () => {
        setSkillsRevision((r) => r + 1);
      });
    } catch {
      return undefined;
    }
  }, [sdk]);

  // Keep the warning available even when the MCP page is closed.
  useLayoutEffect(() => {
    owner.active = true;
    return () => {
      owner.active = false;
      if (owner.raised) sdk.ui.withdrawNotice?.(noticeId, 'removed');
    };
  }, [sdk, owner]);
  useEffect(() => {
    if (!issue) return;
    sdk.ui.publishNotice?.({
      id: noticeId, title: text[issue], viewId, suppressWhenVisible: true,
      action: { id: 'open_record',  label: text.open, run: () => {
        if (owner.active && owner.raised) sdk.ui.navigate(viewId);
      } },
    });
  }, [sdk, owner, issue, text]);
  return <Context.Provider value={{owner, zh, text, issue, skillsRevision, report}}>{children}</Context.Provider>;
}
