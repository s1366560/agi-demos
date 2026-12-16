import { useCallback, useEffect, useRef } from 'react';

import type { EventStreamFrameDto } from '@/generated/EventStreamFrameDto';
import { hostApiClient, subscribeHostEvents } from '@/services/hostApiClient';
import type { SlotRegistry } from '@/slots/SlotRegistry';

export const SESSION_DYNAMIC_PLUGIN_TOPICS = [
  'host.session_plugin.proposed',
  'host.session_plugin.mounted',
  'host.session_plugin.denied',
  'host.session_plugin.disposed',
  'host.plugin.recommended',
] as const;

interface SessionUiSlotPayload {
  slot: string;
  entry_id: string;
  html: string;
  match_key?: string | null;
  order?: number;
}

interface ProposedSessionPlugin {
  plugin_id: string;
  rev: string;
  session_id: string;
  title: string;
  description: string;
  tools: string[];
  ui_slot?: SessionUiSlotPayload | null;
}

interface PluginRecommendation {
  recommendation_id: string;
  session_id: string | null;
  plugin_id: string;
  title: string;
  reason: string;
  action: 'enable' | 'install';
  source?: string | null;
  permissions: string[];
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
): (frame: EventStreamFrameDto) => void {
  const activeSessionRef = useRef<string | null>(activeSessionId);
  activeSessionRef.current = activeSessionId;
  const frameHandlerRef = useRef<((frame: EventStreamFrameDto) => void) | null>(null);

  useEffect(() => {
    if (!enabled) {
      frameHandlerRef.current = null;
      return;
    }

    const approvalDisposers = new Map<string, () => void>();
    const mountedDisposers = new Map<string, { sessionId: string; pluginId: string; dispose: () => void }>();
    const recDisposers = new Map<string, () => void>();

    const disposeSessionEntries = (sessionId: string) => {
      for (const [key, dispose] of Array.from(approvalDisposers.entries())) {
        if (key.startsWith(`${sessionId}:`)) {
          dispose();
          approvalDisposers.delete(key);
        }
      }
      for (const [key, rec] of Array.from(mountedDisposers.entries())) {
        if (rec.sessionId === sessionId) {
          rec.dispose();
          mountedDisposers.delete(key);
        }
      }
    };

    const unsubError = slotRegistry.onRenderError((err) => {
      const sid = err.session_id ?? activeSessionRef.current;
      if (!sid) return;
      const isDynamic = Array.from(mountedDisposers.values()).some(
        (m) => m.sessionId === sid && m.pluginId === err.plugin_id,
      );
      if (!isDynamic) return;
      void hostApiClient.reportSessionPluginRenderError(sid, { error: err }).catch(() => {});
    });

    const handleFrame = (frame: EventStreamFrameDto) => {
      const payload = frame.payload ?? {};
      if (frame.topic === 'host.session_plugin.proposed') {
          const item = payload as unknown as ProposedSessionPlugin;
          if (!item.plugin_id || !item.rev || !item.session_id) return;
          const key = `${item.session_id}:${item.plugin_id}@${item.rev}`;
          approvalDisposers.get(key)?.();
          const dispose = slotRegistry.register('conversation.composer', {
            id: `session-plugin-approval:${key}`,
            pluginId: 'host',
            scope: 'session',
            order: 20,
            render: (props, next, children) => {
              const sid = (props as { sessionId?: string | null })?.sessionId;
              if (sid && sid !== item.session_id) return next ? next(props) : children;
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
                            .catch((err) => onNotify(String(err)));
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
                            .catch((err) => onNotify(String(err)));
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
          approvalDisposers.set(key, dispose);
        } else if (frame.topic === 'host.session_plugin.mounted') {
          const item = payload as unknown as ProposedSessionPlugin;
          if (!item.plugin_id || !item.rev || !item.session_id) return;
          const approvalKey = `${item.session_id}:${item.plugin_id}@${item.rev}`;
          approvalDisposers.get(approvalKey)?.();
          approvalDisposers.delete(approvalKey);

          const mountKey = `${item.session_id}:${item.plugin_id}`;
          mountedDisposers.get(mountKey)?.dispose();
          if (item.ui_slot?.slot && item.ui_slot?.entry_id) {
            const uiSlot = item.ui_slot;
            const dispose = slotRegistry.register(uiSlot.slot, {
              id: uiSlot.entry_id,
              pluginId: item.plugin_id,
              rev: item.rev,
              scope: 'session',
              order: uiSlot.order ?? 100,
              matchKey: uiSlot.match_key ?? undefined,
              render: () => (
                <iframe
                  title={`${item.plugin_id}@${item.rev}`}
                  sandbox="allow-scripts"
                  srcDoc={uiSlot.html}
                  data-testid="session-plugin-iframe"
                  data-plugin-id={item.plugin_id}
                  data-rev={item.rev}
                />
              ),
            });
            mountedDisposers.set(mountKey, {
              sessionId: item.session_id,
              pluginId: item.plugin_id,
              dispose,
            });
          }
        } else if (frame.topic === 'host.session_plugin.denied') {
          const item = payload as unknown as ProposedSessionPlugin;
          const approvalKey = `${item.session_id}:${item.plugin_id}@${item.rev}`;
          approvalDisposers.get(approvalKey)?.();
          approvalDisposers.delete(approvalKey);
        } else if (frame.topic === 'host.session_plugin.disposed') {
          const sid = typeof payload.session_id === 'string' ? payload.session_id : '';
          if (sid) disposeSessionEntries(sid);
        } else if (frame.topic === 'host.plugin.recommended') {
          const rec = payload as unknown as PluginRecommendation;
          if (!rec.recommendation_id || !rec.plugin_id) return;
          recDisposers.get(rec.recommendation_id)?.();
          const dispose = slotRegistry.register('conversation.composer', {
            id: `plugin-recommendation:${rec.recommendation_id}`,
            pluginId: 'host',
            scope: 'session_maybe',
            order: 25,
            render: (props, next, children) => {
              const sid = (props as { sessionId?: string | null })?.sessionId;
              if (rec.session_id && sid && sid !== rec.session_id) {
                return next ? next(props) : children;
              }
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
                              recDisposers.get(rec.recommendation_id)?.();
                              recDisposers.delete(rec.recommendation_id);
                              return onAssemblyChanged();
                            })
                            .catch((err) => onNotify(String(err)));
                        }}
                      >
                        {rec.action === 'install' ? 'Install' : 'Enable'}
                      </button>
                      <button
                        type="button"
                        className="btn ghost sm"
                        data-testid="plugin-recommend-dismiss-btn"
                        onClick={() => {
                          recDisposers.get(rec.recommendation_id)?.();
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
          recDisposers.set(rec.recommendation_id, dispose);
        }
    };

    frameHandlerRef.current = handleFrame;
    const unsubEvents = managedExternally
      ? undefined
      : subscribeHostEvents(SESSION_DYNAMIC_PLUGIN_TOPICS, handleFrame);

    return () => {
      frameHandlerRef.current = null;
      unsubError();
      unsubEvents?.();
      for (const dispose of approvalDisposers.values()) dispose();
      for (const entry of mountedDisposers.values()) entry.dispose();
      for (const dispose of recDisposers.values()) dispose();
    };
  }, [enabled, managedExternally, onAssemblyChanged, onNotify, slotRegistry]);

  return useCallback((frame: EventStreamFrameDto) => {
    frameHandlerRef.current?.(frame);
  }, []);
}
