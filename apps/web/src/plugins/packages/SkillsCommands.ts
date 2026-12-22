import { useCallback, useEffect, useState } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { AgentPorts } from '@agistack/agent-runtime-ui/ports';
import type { UiLeaseDto } from '@/generated/UiLeaseDto';

type List = AgentPorts['listSkills'];
type Draft = Parameters<List>[1];

function query(session: string | null, draft: Draft) {
  if (session) return '?' + new URLSearchParams({session_id:session});
  if (draft === undefined) return '';
  const folders = draft?.folders.filter(folder => !folder.mode);
  if (!folders?.length) return '?workspace=none';
  return '?' + new URLSearchParams({selection:JSON.stringify({...draft,folders})});
}

// Chat receives only the suggestions reader and invalidation counter. The
// settings editor and resource panel keep their own editing state in frames.
export function useSkillsCommands(sdk?: PluginUiSdk, lease?: UiLeaseDto) {
  const current = lease && lease.plugin_id === 'agistack.skills-rules' && sdk?.pluginId === lease.plugin_id &&
    sdk.execution?.id === lease.lease_id && sdk.execution.generation === lease.generation ? sdk : undefined;
  const [skillsRevision, setRevision] = useState(0);
  useEffect(() => current?.events.subscribe('skills.changed', () => setRevision(r => r + 1)), [current]);
  const listSkills = useCallback<List>(async (session, draft) => {
    if (!current) return [];
    const scope = current.scope.getSnapshot();
    if (scope.sessionId !== session) return [];
    const result = await current.routes.fetch<Awaited<ReturnType<List>>>('/skills' + query(session,draft));
    const next = current.scope.getSnapshot();
    if (next.sessionId !== session || next.workspaceGeneration !== scope.workspaceGeneration) return [];
    return Array.isArray(result) ? result : [];
  }, [current]);
  return {listSkills,skillsRevision};
}
