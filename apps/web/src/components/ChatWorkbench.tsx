import React, { useState } from 'react';
import { AlertTriangle, CornerDownLeft, GitFork, Send, Square, Zap } from 'lucide-react';
import { useShallow } from 'zustand/react/shallow';

import { ToolCard } from '@/components/ToolCard';
import { SlotHost } from '@/slots/SlotRegistry';
import { useSessionStore } from '@/stores/sessionStore';

import type { SessionEventDto } from '@/generated/SessionEventDto';

export interface ChatWorkbenchProps {
  onSend: (message: string) => void;
  onSteer: (message: string) => void;
  onCancel: () => void;
  onFork: () => void;
}

function isRenderableMessage(ev: SessionEventDto): boolean {
  return (
    ev.event_type === 'user_message' ||
    ev.event_type === 'assistant_message' ||
    ev.event_type === 'system_message'
  );
}

const EMPTY_EVENTS: SessionEventDto[] = [];

export function ChatWorkbench({
  onSend,
  onSteer,
  onCancel,
  onFork,
}: ChatWorkbenchProps): React.JSX.Element {
  const [draft, setDraft] = useState('');

  const { activeSessionId, events, snapshot, streaming, presets, selectedPresetId, setSelectedPresetId } =
    useSessionStore(
      useShallow((s) => {
        const sid = s.activeSessionId;
        return {
          activeSessionId: sid,
          events: sid ? (s.eventsBySession[sid] ?? EMPTY_EVENTS) : EMPTY_EVENTS,
          snapshot: sid ? s.snapshotsBySession[sid] : undefined,
          streaming: sid ? s.streamingBySession[sid] : undefined,
          presets: s.presets,
          selectedPresetId: s.selectedPresetId,
          setSelectedPresetId: s.setSelectedPresetId,
        };
      }),
    );

  const isStreaming = Boolean(streaming?.active);
  const awaitingHuman =
    snapshot?.last_turn_end_reason === 'awaiting_human' ||
    (snapshot?.pending_hitl_calls.length ?? 0) > 0;

  const submit = (): void => {
    const trimmed = draft.trim();
    if (!trimmed) return;
    if (isStreaming) {
      onSteer(trimmed);
    } else {
      onSend(trimmed);
    }
    setDraft('');
  };

  return (
    <>
      <div className="topbar">
        <div className="topbar-left">
          <span className="mono" style={{ color: 'var(--text-secondary)' }}>
            {activeSessionId ?? 'no session selected'}
          </span>
          {snapshot && (
            <div className="usage-bar">
              <span>turn {snapshot.current_turn}</span>
              <span>in {snapshot.total_usage.prompt_tokens}</span>
              <span>out {snapshot.total_usage.completion_tokens}</span>
              <span>cache_r {snapshot.total_usage.cached_tokens}</span>
              <span>cache_w {snapshot.total_usage.cache_write_tokens}</span>
            </div>
          )}
        </div>

        <div className="topbar-right">
          {presets.length > 0 && (
            <select
              aria-label="Agent preset"
              className="select-input"
              value={selectedPresetId ?? ''}
              onChange={(e) => setSelectedPresetId(e.target.value || null)}
            >
              {presets.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.display_name} ({p.model})
                </option>
              ))}
            </select>
          )}
          <button
            type="button"
            className="btn"
            disabled={!activeSessionId}
            onClick={onFork}
            title="Zero-copy fork current session"
          >
            <GitFork size={14} />
            Fork
          </button>
          <SlotHost name="header.actions" props={{ sessionId: activeSessionId }} />
        </div>
      </div>

      <div className="workspace-body">
        {awaitingHuman && (
          <div className="hitl-banner" role="alert">
            <span style={{ display: 'inline-flex', alignItems: 'center', gap: 8 }}>
              <AlertTriangle size={16} />
              <span>
                Session paused awaiting human decision
                {snapshot && snapshot.pending_hitl_calls.length > 0
                  ? ` (${snapshot.pending_hitl_calls.join(', ')})`
                  : ''}. Send a response below to resume.
              </span>
            </span>
          </div>
        )}

        <div className="message-list">
          {events.filter(isRenderableMessage).length === 0 && !streaming && (
            <div className="empty-state">
              Start a conversation with AGI Stack. Messages, tool cards, and team tasks stream directly from the unified Rust harness.
            </div>
          )}

          {events.filter(isRenderableMessage).map((ev) => {
            const isUser = ev.event_type === 'user_message';
            return (
              <div
                key={ev.seq}
                className={`message-card ${isUser ? 'user' : ''}`}
              >
                <div className="message-role">
                  <span>{ev.event_type.replace('_message', '')}</span>
                  <span className="mono">#{ev.seq}</span>
                </div>
                <div className="message-body">{ev.text ?? ''}</div>
              </div>
            );
          })}

          {streaming && (streaming.text || streaming.thinking || streaming.active) && (
            <div className="message-card streaming" data-testid="streaming-message">
              <div className="message-role">
                <span>assistant (streaming)</span>
                <span className="mono">
                  turn {streaming.turn} · step {streaming.step}
                </span>
              </div>
              {streaming.thinking && (
                <div className="thinking-box">{streaming.thinking}</div>
              )}
              <div className="message-body">{streaming.text || '...'}</div>
            </div>
          )}
        </div>

        {snapshot && snapshot.tool_cards.length > 0 && (
          <div className="tool-grid">
            {snapshot.tool_cards.map((card) => (
              <ToolCard key={card.call_id} card={card} />
            ))}
          </div>
        )}
      </div>

      <SlotHost name="chat.composer_wrap" props={{ sessionId: activeSessionId, isStreaming }}>
        <div className="composer">
          <div className="composer-inner">
            <textarea
              className="text-area composer-input"
              placeholder={
                isStreaming
                  ? 'Type mid-turn steer guidance (applied on next step)...'
                  : 'Ask AGI Stack to inspect files, run tools, search memory, or coordinate subagents...'
              }
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === 'Enter' && !e.shiftKey) {
                  e.preventDefault();
                  submit();
                }
              }}
            />
            {isStreaming && (
              <button
                type="button"
                className="btn danger"
                onClick={onCancel}
                title="Cancel active turn"
              >
                <Square size={14} />
                Stop
              </button>
            )}
            <button
              type="button"
              className="btn primary"
              disabled={!draft.trim()}
              onClick={submit}
            >
              {isStreaming ? (
                <>
                  <Zap size={14} />
                  Steer
                </>
              ) : (
                <>
                  <Send size={14} />
                  Send
                  <CornerDownLeft size={12} />
                </>
              )}
            </button>
          </div>
        </div>
      </SlotHost>
    </>
  );
}
