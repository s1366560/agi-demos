import { useLayoutEffect, useRef, useState } from 'react';
import { usePluginScope, type PluginScope, type PluginUiSdk, type RightbarTabProps } from '@agistack/plugin-ui-sdk';

const english = {
  revert: 'Revert unconfirmed. Refresh and check the file before reverting again.',
  changes: 'Could not load file changes.',
  artifacts: 'Could not load session deliverables.',
  open: 'Review changes',
  copy: 'Could not copy the path.',
  copied: 'Path copied.',
  file: 'Could not open the file.',
};
const chinese: typeof english = {
  revert: '尚未确认文件是否已还原，请刷新并检查文件后再操作。',
  changes: '无法加载文件变更。',
  artifacts: '无法加载当前会话的交付物。',
  open: '查看变更',
  copy: '无法复制路径。',
  copied: '已复制路径。',
  file: '无法打开文件。',
};
export const feedbackCopy = (locale:string) => locale.startsWith('zh') ? chinese : english;
export type Failure = 'revert'|'changes'|'artifacts';
export const reviewScope = (scope:PluginScope) =>
  JSON.stringify([scope.sessionId,scope.workspaceGeneration,scope.workspaceRevision]);

const page = 'agistack.deliverables:changes';

export function useReviewNotice(sdk:PluginUiSdk, failure?:Failure, tab?:RightbarTabProps) {
  const state = usePluginScope(sdk);
  const scope = reviewScope(state);
  const copy = feedbackCopy(state.locale);
  const sessionId = state.sessionId ?? undefined;
  const id = tab ? 'panel:' + tab.id : 'page';
  const visible = tab?.visible;
  const focus = tab?.focus;
  const raised = useRef(false);
  useLayoutEffect(() => () => {
    if (raised.current) sdk.ui.withdrawNotice?.(id,'removed');
    raised.current = false;
  }, [sdk,id,scope]);
  useLayoutEffect(() => {
    if (!sdk.ui.publishNotice) return;
    if (!failure) {
      if (raised.current) sdk.ui.withdrawNotice?.(id,'resolved');
      raised.current = false;
      return;
    }
    let live = true;
    raised.current = true;
    sdk.ui.publishNotice({
      id, sessionId, title:copy[failure], inline:visible,
      // The dock is visible inside Chat, independently of the Changes page.
      viewId:tab ? undefined : page, suppressWhenVisible:visible === undefined,
      action:{ id: 'open_record', label:copy.open,run:()=>{
        if (!live || reviewScope(sdk.scope.getSnapshot()) !== scope) return;
        if (focus) focus();
        else sdk.ui.navigate(page);
      }},
    });
    return () => { live = false; };
  }, [sdk,scope,sessionId,id,visible,focus,failure,copy]);
}

// Only keep the safe issue kind for the standalone view between visits.
// A pinned tab has its own lease, lifetime and focus callback.
export type PageIssue = {owner:PluginUiSdk; scope:string; failure:Failure};
export function usePageIssue(sdk:PluginUiSdk) {
  const [issue,report] = useState<PageIssue>();
  const scope = reviewScope(usePluginScope(sdk));
  const current = issue?.owner === sdk && issue.scope === scope;
  useReviewNotice(sdk,current ? issue.failure : undefined);
  useLayoutEffect(() => {
    if (issue && !current) report(undefined);
  }, [issue,current]);
  return report;
}
