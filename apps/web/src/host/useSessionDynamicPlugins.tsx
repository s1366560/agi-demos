import type { SessionUiSlotSpec as SessionUiSlotPayload } from '@/generated/SessionUiSlotSpec';
import type { SessionPluginView as ProposedSessionPlugin } from '@/generated/SessionPluginView';
import type { PluginRecommendation } from '@/generated/PluginRecommendation';
import { useCallback, useEffect, useRef } from 'react';

import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';
import type { SlotRegistry } from '@/slots/SlotRegistry';
import type { NotificationStore } from './notifications/store';
import { localeRuntime } from '@/i18n/localeRuntime';

export const SESSION_DYNAMIC_PLUGIN_TOPICS = [
  'host.session_plugin.proposed',
  'host.session_plugin.mounted',
  'host.session_plugin.denied',
  'host.session_plugin.disposed',
  'host.plugin.recommended',
] as const;

type Registration = { sessionId: string | null; dispose: () => void };
type MountedRegistration = Registration & { rev: string; slot: string; entryId: string };

// Bare fragments have no color scheme, so Chromium paints an opaque white
// canvas in dark workspaces. Complete documents control their own appearance.
function panelDocument({ slot, html }: SessionUiSlotPayload): string {
  if (slot !== 'conversation.composer' || /^\s*<(?:!doctype|html|head|meta)\b/i.test(html)) return html;
  return '<meta name="color-scheme" content="light dark">' + html;
}

/**
 * Bridges Section 3.6.2 (session-scoped dual-plane dynamic plugins with
 * `conversation.composer` approval, render-error feedback, and session disposal)
 * and Section 3.6.3 (Agent-First plugin recommendation ActionCard) onto the
 * Host `SlotRegistry`.
 */
export function useSessionDynamicPlugins(
  enabled: boolean,
  activeSessionId: string | null,
  slotRegistry: SlotRegistry,
  onNotify: (message: string) => void,
  onAssemblyChanged: () => Promise<void>,
  managedExternally = false,
  restoreTenantId?: string,
  notices?: NotificationStore,
): (frame: EventStreamFrameDto) => void {
  const activeSessionRef = useRef<string | null>(activeSessionId);
  activeSessionRef.current = activeSessionId;
  const frameHandlerRef = useRef<((frame: EventStreamFrameDto) => void) | null>(null);
  const restoreRef = useRef<((sid: string, tenant: string) => () => void) | null>(null);

  useEffect(() => {
    if (!enabled) {
      frameHandlerRef.current = null;
      return;
    }

    const approvalDisposers = new Map<string, Registration>();
    const mountedDisposers = new Map<string, MountedRegistration>();
    const recDisposers = new Map<string, Registration>();

    const disposeSessionEntries = (sessionId?: string) => {
      for (const entries of [approvalDisposers, mountedDisposers, recDisposers]) {
        for (const [key, entry] of entries) {
          if (sessionId === undefined || entry.sessionId === sessionId) {
            entry.dispose();
            entries.delete(key);
          }
        }
      }
    };

    const unsubError = slotRegistry.onRenderError((err) => {
      const sid = err.session_id;
      if (!sid || sid !== activeSessionRef.current) return;
      const mounted = mountedDisposers.get(`${sid}:${err.plugin_id}`);
      if (!mounted || mounted.rev !== err.rev || mounted.slot !== err.slot || mounted.entryId !== err.entry_id) return;
      void hostApiClient.reportSessionPluginRenderError(sid, { error: err }).catch(() => {});
    });

    const apply = (topic: string, payload: EventStreamFrameDto['payload']) => {
        if (topic === 'host.session_plugin.proposed') {
          const item = payload as unknown as ProposedSessionPlugin;
          if (![item.plugin_id, item.rev, item.session_id].every(value => typeof value === 'string' && value)) return;
          const key = `${item.session_id}:${item.plugin_id}@${item.rev}`;
          if (approvalDisposers.has(key)) return;
          const dispose = slotRegistry.register('conversation.composer', {
            id: `session-plugin-approval:${key}`,
            pluginId: 'host',
            scope: 'session',
            boundSessionId: item.session_id,
            order: 20,
            render: (props, next, children) => {
              return (
                <>
                  <div
                    className="approval-card"
                    data-testid="session-plugin-approval-card"
                    data-plugin-id={item.plugin_id}
                    data-rev={item.rev}
                  >
                    <div className="approval-card-header">
                      <strong>{item.title || item.plugin_id}</strong>
                      <span>{`${item.plugin_id}@${item.rev}`}</span>
                    </div>
                    {item.description && <p className="approval-card-body">{item.description}</p>}
                    <div className="approval-card-actions">
                      <button
                        type="button"
                        className="btn primary sm"
                        data-testid="session-plugin-approve-btn"
                        onClick={() => {
                          void hostApiClient
                            .approveSessionPlugin(item.session_id, {
                              plugin_id: item.plugin_id,
                              rev: item.rev,
                              reason: null,
                            })
                            .catch(() => onNotify(localeRuntime.translate('notice.failed')));
                        }}
                      >
                        Approve
                      </button>
                      <button
                        type="button"
                        className="btn ghost sm"
                        data-testid="session-plugin-deny-btn"
                        onClick={() => {
                          void hostApiClient
                            .denySessionPlugin(item.session_id, {
                              plugin_id: item.plugin_id,
                              rev: item.rev,
                              reason: 'denied by user',
                            })
                            .catch(() => onNotify(localeRuntime.translate('notice.failed')));
                        }}
                      >
                        Deny
                      </button>
                    </div>
                  </div>
                  {next ? next(props) : children}
                </>
              );
            },
          });
          approvalDisposers.set(key, { sessionId: item.session_id, dispose });
        } else if (topic === 'host.session_plugin.mounted') {
          const item = payload as unknown as ProposedSessionPlugin;
          if (![item.plugin_id, item.rev, item.session_id].every(value => typeof value === 'string' && value)) return;
          const approvalKey = `${item.session_id}:${item.plugin_id}@${item.rev}`;
          approvalDisposers.get(approvalKey)?.dispose();
          approvalDisposers.delete(approvalKey);

          const mountKey = `${item.session_id}:${item.plugin_id}`;
          if (mountedDisposers.get(mountKey)?.rev === item.rev) return;
          mountedDisposers.get(mountKey)?.dispose();
          mountedDisposers.delete(mountKey);
          if (item.ui_slot?.slot && item.ui_slot.entry_id && typeof item.ui_slot.html === 'string') {
            const uiSlot = item.ui_slot;
            const dispose = slotRegistry.register(uiSlot.slot, {
              id: uiSlot.entry_id,
              pluginId: item.plugin_id,
              rev: item.rev,
              scope: 'session',
              boundSessionId: item.session_id,
              order: uiSlot.order ?? 100,
              matchKey: uiSlot.match_key ?? undefined,
              render: (props, next, children) => (
                <>
                  <iframe
                    title={`${item.plugin_id}@${item.rev}`}
                    sandbox="allow-scripts"
                    srcDoc={panelDocument(uiSlot)}
                    className="session-plugin-frame"
                    data-testid="session-plugin-iframe"
                    data-plugin-id={item.plugin_id}
                    data-rev={item.rev}
                  />
                  {next ? next(props) : slotRegistry.getBucket(uiSlot.slot)?.mode === 'hoc' && children}
                </>
              ),
            });
            mountedDisposers.set(mountKey, {
              sessionId: item.session_id,
              rev: item.rev,
              entryId: uiSlot.entry_id,
              slot: uiSlot.slot,
              dispose,
            });
          }
        } else if (topic === 'host.session_plugin.denied') {
          const item = payload as unknown as ProposedSessionPlugin;
          const approvalKey = `${item.session_id}:${item.plugin_id}@${item.rev}`;
          approvalDisposers.get(approvalKey)?.dispose();
          approvalDisposers.delete(approvalKey);
        } else if (topic === 'host.session_plugin.disposed') {
          const sid = typeof payload.session_id === 'string' ? payload.session_id : '';
          if (sid) disposeSessionEntries(sid);
        } else if (topic === 'host.plugin.recommended') {
          const rec = payload as unknown as PluginRecommendation;
          if (!rec.recommendation_id || !rec.plugin_id || !['install', 'enable'].includes(rec.action)
            || (rec.action === 'install' && !rec.source)) return;
          recDisposers.get(rec.recommendation_id)?.dispose();
          const dispose = slotRegistry.register('conversation.composer', {
            id: `plugin-recommendation:${rec.recommendation_id}`,
            pluginId: 'host',
            scope: 'session_maybe',
            boundSessionId: rec.session_id ?? undefined,
            order: 25,
            render: (props, next, children) => {
              return (
                <>
                  <div
                    className="approval-card"
                    data-testid="plugin-recommendation-card"
                    data-plugin-id={rec.plugin_id}
                  >
                    <div className="approval-card-header">
                      <strong>{rec.title || rec.plugin_id}</strong>
                      <span>{rec.plugin_id}</span>
                    </div>
                    <p className="approval-card-body">{rec.reason}</p>
                    <div className="approval-card-actions">
                      <button
                        type="button"
                        className="btn primary sm"
                        data-testid="plugin-recommend-confirm-btn"
                        onClick={() => {
                          const run =
                            rec.action === 'install' && rec.source
                              ? hostApiClient.installPlugin({
                                  spec: rec.source,
                                  allow_incompatible: false,
                                  accept_risk: false,
                                  risk_reason: null,
                                })
                              : hostApiClient.togglePlugin(rec.plugin_id, { enabled: true });
                          void run
                            .then(() => {
                              recDisposers.get(rec.recommendation_id)?.dispose();
                              recDisposers.delete(rec.recommendation_id);
                              return onAssemblyChanged();
                            })
                            .catch(() => onNotify(localeRuntime.translate('notice.failed')));
                        }}
                      >
                        {rec.action === 'install' ? 'Install' : 'Enable'}
                      </button>
                      <button
                        type="button"
                        className="btn ghost sm"
                        data-testid="plugin-recommend-dismiss-btn"
                        onClick={() => {
                          recDisposers.get(rec.recommendation_id)?.dispose();
                          recDisposers.delete(rec.recommendation_id);
                        }}
                      >
                        Dismiss
                      </button>
                    </div>
                  </div>
                  {next ? next(props) : children}
                </>
              );
            },
          });
          recDisposers.set(rec.recommendation_id, { sessionId: rec.session_id, dispose });
        }
    };

    // A window reload loses its local registrations. Live events received while
    // reading the host snapshot take precedence over the corresponding rows.
    let restoring: { sid: string; changed: Set<string> } | undefined;
    restoreRef.current = (sid, tenant) => {
      const controller = new AbortController();
      const publication = notices?.connect('', controller.signal);
      const restore = async () => {
        if (controller.signal.aborted || restoring || sid !== activeSessionRef.current) return;
        const request = { sid, changed: new Set<string>() };
        restoring = request;
        try {
          const snapshot = await hostApiClient.listSessionPlugins(sid);
          if (restoring !== request || snapshot.session_id !== sid) return;
          for (const row of snapshot.plugins) {
            if (row.session_id !== sid || row.tenant_id !== tenant) continue;
            if (row.status === 'mounted' && !request.changed.has(String(row.plugin_id))) {
              apply('host.session_plugin.mounted', row);
            } else if (row.status === 'pending_approval' && !request.changed.has(`${row.plugin_id}@${row.rev}`)) {
              apply('host.session_plugin.proposed', row);
            }
          }
          publication?.withdrawNotice('restore', 'resolved');
        } catch {
          if (restoring !== request) return;
          const title = localeRuntime.translate('notice.session');
          if (!publication) onNotify(title);
          else publication.publishNotice({
            id: 'restore', title,
            action: { label: localeRuntime.translate('auth.retry'), run: restore },
          });
        } finally {
          if (restoring === request) restoring = undefined;
        }
      };
      void restore();
      return () => {
        controller.abort();
        if (restoring?.sid === sid) restoring = undefined;
      };
    };

    const handleFrame = (frame: EventStreamFrameDto) => {
      if (frame.source_plugin !== 'host') return;
      const { topic, payload } = frame;
      if (payload.tenant_id && payload.tenant_id !== frame.tenant_id) return;
      if (restoring && restoring.sid === payload.session_id) {
        if (topic === 'host.session_plugin.disposed') restoring = undefined;
        else if (topic === 'host.session_plugin.mounted' || topic === 'host.session_plugin.denied') {
          restoring.changed.add(`${payload.plugin_id}@${payload.rev}`);
          if (topic === 'host.session_plugin.mounted') restoring.changed.add(String(payload.plugin_id));
        }
      }
      apply(topic, payload);
    };
    frameHandlerRef.current = handleFrame;
    const unsubEvents = managedExternally
      ? undefined
      : subscribeHostEvents(SESSION_DYNAMIC_PLUGIN_TOPICS, handleFrame);

    return () => {
      frameHandlerRef.current = null;
      restoreRef.current = null;
      restoring = undefined;
      unsubError();
      unsubEvents?.();
      disposeSessionEntries();
    };
  }, [enabled, managedExternally, onAssemblyChanged, onNotify, slotRegistry, notices]);

  useEffect(() => {
    if (enabled && activeSessionId && restoreTenantId) {
      return restoreRef.current?.(activeSessionId, restoreTenantId);
    }
  }, [activeSessionId, restoreTenantId, enabled, managedExternally, onAssemblyChanged, onNotify, slotRegistry, notices]);

  return useCallback((frame: EventStreamFrameDto) => {
    frameHandlerRef.current?.(frame);
  }, []);
}
