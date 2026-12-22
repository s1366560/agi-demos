import type { PluginNotice } from '@agistack/plugin-ui-sdk';

// The SDK is also called by plain JS. This is an in-process contract, including
// a callback that cannot be expressed by the signed package's JSON manifest.
export function isNoticeId(value: unknown, limit = 512): value is string {
  return typeof value === 'string' && value.length <= limit && value.trim().length > 0;
}

export function parsePluginNotice(value: unknown): PluginNotice | undefined {
  if (!value || typeof value !== 'object' || Array.isArray(value)) return;
  const { kind, reason, id, title, detail, context, sessionId, viewId, suppressWhenVisible, inline, action } =
    value as Partial<PluginNotice>;
  if (!isNoticeId(id) || !isNoticeId(title,2048)) return;
  if (kind !== undefined && kind !== 'notice' && kind !== 'action_required') return;
  if (reason !== undefined && !isNoticeId(reason)) return;
  if (detail !== undefined && (typeof detail !== 'string' || detail.length > 8192)) return;
  if (context !== undefined && (typeof context !== 'string' || context.length > 2048)) return;
  if (sessionId !== undefined && !isNoticeId(sessionId)) return;
  if (viewId !== undefined && !isNoticeId(viewId)) return;
  if (inline !== undefined && typeof inline !== 'boolean') return;
  if (suppressWhenVisible !== undefined && typeof suppressWhenVisible !== 'boolean') return;

  let bound: PluginNotice['action'];
  if (action !== undefined) {
    if (!action || typeof action !== 'object' || Array.isArray(action)) return;
    const { label, run } = action;
    if (!isNoticeId(label) || typeof run !== 'function') return;
    if (action.id !== undefined && !isNoticeId(action.id)) return;
    bound = { id: action.id, label, run: run.bind(action) };
  }
  // Keep only supported fields. Source, lifetime and placement belong to the shell.
  return { kind, reason, id, title, detail, context, sessionId, viewId, suppressWhenVisible, inline, action: bound };
}
