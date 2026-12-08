import React, { Profiler, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { createRoot } from 'react-dom/client';

import { mountTranscriptViewport } from '../../../packages/plugin-slots/src/ui/transcriptViewport';
import '../browser-qa/timeline-streaming.fixture.css';

interface TimelineItem {
  key: string;
  id: string;
  type: string;
  role?: string;
  content: string;
  toolName?: string;
  toolCallId?: string;
  toolOutput?: unknown;
  metadata?: Record<string, unknown>;
}

function makeItem(n: number, type: string, extra: Record<string, unknown> = {}): TimelineItem {
  const payload = (extra.payload as Record<string, unknown> | undefined) ?? undefined;
  const id = (extra.id as string | undefined) ?? `item-${n}`;
  return {
    key: id,
    id,
    type,
    role: extra.role as string | undefined,
    content: (extra.content as string | undefined) ?? '',
    toolName: extra.toolName as string | undefined,
    toolCallId: (payload?.tool_call_id as string | undefined) ?? undefined,
    toolOutput: extra.toolOutput,
    metadata: extra.metadata as Record<string, unknown> | undefined,
  };
}

function history(count: number, start = 0): TimelineItem[] {
  return Array.from({ length: count }, (_, i) => {
    const n = i + start;
    const user = n % 2 === 0;
    return makeItem(n, user ? 'user_message' : 'assistant_message', {
      role: user ? 'user' : 'assistant',
      content: user
        ? `History entry ${n} with some stable text.`
        : `Paragraph ${n} before the reading anchor.\n\nReference paragraph ${n}.`,
    });
  });
}

function renderMarkdownBlocks(content: string, query: string): React.ReactNode {
  const fenceIdx = content.indexOf('\n\n```');
  const prose = fenceIdx >= 0 ? content.slice(0, fenceIdx) : content;
  const fenced = fenceIdx >= 0 ? content.slice(fenceIdx + 2) : '';
  const paragraphs = prose ? prose.split('\n\n') : [];
  let codeBody: string | null = null;
  if (fenced.startsWith('```')) {
    const firstNl = fenced.indexOf('\n');
    const afterLang = firstNl >= 0 ? fenced.slice(firstNl + 1) : '';
    codeBody = afterLang.endsWith('\n```')
      ? afterLang.slice(0, -4)
      : afterLang.replace(/```$/, '');
  }
  const renderText = (text: string) => {
    if (!query || !text.includes(query)) return text;
    const parts = text.split(query);
    return parts.map((part, idx) => (
      <React.Fragment key={idx}>
        {part}
        {idx < parts.length - 1 ? <mark className="chat-search-highlight">{query}</mark> : null}
      </React.Fragment>
    ));
  };
  return (
    <div className="markdown-content">
      {paragraphs.map((p, idx) => (
        <p key={idx}>{renderText(p)}</p>
      ))}
      {codeBody !== null ? (
        <pre>
          <code>{codeBody}</code>
        </pre>
      ) : null}
    </div>
  );
}

let items: TimelineItem[] = history(48);
let nextId = 48;
let conversationId = 'thread';
let catalogRevision = 0;
let hasMore = false;
let loadingEarlier = false;
const stats = { commits: 0, renderMs: 0 };
let notifyRender: (() => void) | null = null;

function triggerRender() {
  notifyRender?.();
}

const transcript = {
  reset(count = 48, more = false, scope = 'thread') {
    conversationId = scope;
    items = history(count);
    nextId = count;
    hasMore = more;
    loadingEarlier = false;
    triggerRender();
  },
  event(type: string, data: Record<string, unknown>) {
    if (type === 'thought_start') {
      items = [...items, makeItem(nextId++, 'thought', { id: 'streaming-thought-replay', content: '', metadata: { streaming: true } })];
    } else if (type === 'thought_delta') {
      const delta = String(data.delta ?? '');
      const idx = items.findIndex((it) => it.id === 'streaming-thought-replay');
      if (idx >= 0) {
        items = items.map((it, i) => (i === idx ? { ...it, content: it.content + delta } : it));
      } else {
        items = [...items, makeItem(nextId++, 'thought', { id: 'streaming-thought-replay', content: delta, metadata: { streaming: true } })];
      }
    } else if (type === 'thought') {
      const text = String(data.thought ?? '');
      const idx = items.findIndex((it) => it.id === 'streaming-thought-replay');
      if (idx >= 0) {
        items = items.map((it, i) => (i === idx ? { ...it, content: text, metadata: { streaming: false } } : it));
      } else {
        items = [...items, makeItem(nextId++, 'thought', { content: text })];
      }
    } else if (type === 'act_delta' || type === 'act') {
      const callId = String(data.tool_call_id ?? 'call');
      const id = `tool-${callId}`;
      const toolName = String(data.tool_name ?? 'tool');
      const idx = items.findIndex((it) => it.id === id);
      const content = type === 'act' ? `Running ${toolName}` : `Preparing ${toolName}`;
      if (idx >= 0) {
        items = items.map((it, i) => (i === idx ? { ...it, content, toolName } : it));
      } else {
        items = [...items, makeItem(nextId++, 'act', { id, toolName, content, payload: { tool_call_id: callId } })];
      }
    } else if (type === 'observe') {
      const callId = String(data.tool_call_id ?? 'call');
      const id = `tool-${callId}`;
      const idx = items.findIndex((it) => it.id === id);
      if (idx >= 0) {
        items = items.map((it, i) => (i === idx ? { ...it, type: 'observe', content: 'Completed' } : it));
      }
    } else if (type === 'text_start') {
      if (!items.some((it) => it.id === 'streaming-assistant-replay')) {
        items = [...items, makeItem(nextId++, 'assistant_message', { id: 'streaming-assistant-replay', role: 'assistant', content: '' })];
      }
    } else if (type === 'text_delta') {
      const delta = String(data.delta ?? '');
      const idx = items.findIndex((it) => it.id === 'streaming-assistant-replay');
      if (idx >= 0) {
        items = items.map((it, i) => (i === idx ? { ...it, content: it.content + delta } : it));
      } else {
        items = [...items, makeItem(nextId++, 'assistant_message', { id: 'streaming-assistant-replay', role: 'assistant', content: delta })];
      }
    } else if (type === 'text_end') {
      const full = String(data.full_text ?? '');
      items = items.map((it) => (it.id === 'streaming-assistant-replay' ? { ...it, content: full } : it));
    } else if (type === 'assistant_message') {
      const content = String(data.content ?? '');
      const idx = items.findIndex((it) => it.id === 'streaming-assistant-replay');
      if (idx >= 0) {
        items = items.map((it, i) => (i === idx ? { ...it, content } : it));
      } else {
        items = [...items, makeItem(nextId++, 'assistant_message', { role: 'assistant', content })];
      }
    }
    triggerRender();
  },
  append(type: string, extra: Record<string, unknown> = {}) {
    const payload = extra.payload as Record<string, unknown> | undefined;
    const callId = payload?.tool_call_id as string | undefined;
    if (type === 'observe' && callId) {
      const idx = items.findIndex((it) => it.toolCallId === callId);
      if (idx >= 0) {
        items = items.map((it, i) =>
          i === idx
            ? {
                ...it,
                type: 'observe',
                toolOutput: extra.toolOutput,
                content: `${it.toolName ?? 'tool'} finished:\n\n${JSON.stringify(extra.toolOutput)}\n\nExtra result detail.`,
              }
            : it,
        );
        triggerRender();
        return;
      }
    }
    items = [...items, makeItem(nextId++, type, extra)];
    triggerRender();
  },
  edit(id: string, extra: Record<string, unknown>) {
    items = items.map((it) => (it.id === id ? { ...it, ...extra } : it));
    triggerRender();
  },
  promoteDraft() {
    items = items.map((it) =>
      it.id === 'streaming-assistant-replay'
        ? { ...it, id: 'persisted-response', content: 'Final paragraph' }
        : it,
    );
    triggerRender();
  },
  refreshConversationCatalog() {
    catalogRevision += 1;
    triggerRender();
  },
  finishPage() {
    if (!loadingEarlier) throw new Error('Expected a history load initiated by the viewport');
    items = [...history(16, -16), ...items];
    hasMore = false;
    loadingEarlier = false;
    triggerRender();
  },
  get loadingEarlier() {
    return loadingEarlier;
  },
  stats,
};

function ThoughtRow({ item }: { item: TimelineItem }) {
  const [expanded, setExpanded] = useState(true);
  const streaming = Boolean(item.metadata?.streaming);
  const wasStreaming = useRef(streaming);
  const contentRef = useRef<HTMLDivElement>(null);
  const followRef = useRef(true);
  const previousScrollTop = useRef(0);

  useLayoutEffect(() => {
    if (streaming) wasStreaming.current = true;
  }, [streaming]);

  useLayoutEffect(() => {
    const viewport = contentRef.current;
    if (wasStreaming.current && expanded && followRef.current && viewport) {
      viewport.scrollTop = viewport.scrollHeight;
      previousScrollTop.current = viewport.scrollTop;
    }
  }, [item.content, expanded, streaming]);

  return (
    <div className="qa-row" data-timeline-anchor-id={item.id}>
      <button
        type="button"
        className="thought-timeline-toggle"
        aria-expanded={expanded}
        onClick={() => setExpanded((v) => !v)}
      >
        Reasoning
      </button>
      {expanded ? (
        <div
          ref={contentRef}
          className="thought-timeline-content"
          onWheel={(event) => {
            if (event.deltaY < 0 && event.currentTarget.scrollHeight > event.currentTarget.clientHeight) {
              followRef.current = false;
            }
          }}
          onScroll={(event) => {
            const viewport = event.currentTarget;
            if (viewport.scrollTop < previousScrollTop.current) {
              followRef.current = false;
            } else if (viewport.scrollTop > previousScrollTop.current) {
              followRef.current =
                viewport.scrollHeight - viewport.clientHeight - viewport.scrollTop <= 24;
            }
            previousScrollTop.current = viewport.scrollTop;
          }}
        >
          {item.content}
        </div>
      ) : null}
    </div>
  );
}

function TranscriptQaApp() {
  const [, setTick] = useState(0);
  const [following, setFollowing] = useState(true);
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState('');
  const viewportRef = useRef<HTMLDivElement>(null);
  const controllerRef = useRef<ReturnType<typeof mountTranscriptViewport> | null>(null);

  useEffect(() => {
    notifyRender = () => setTick((t) => t + 1);
    return () => {
      notifyRender = null;
    };
  }, []);

  useEffect(() => {
    setSearchOpen(false);
    setSearchQuery('');
    const el = viewportRef.current;
    if (!el) return;
    const ctrl = mountTranscriptViewport(
      el,
      setFollowing,
      () => {
        if (hasMore && !loadingEarlier) {
          loadingEarlier = true;
          setTick((t) => t + 1);
        }
      },
      () => false,
    );
    controllerRef.current = ctrl;
    return () => {
      ctrl.dispose();
      controllerRef.current = null;
    };
  }, [conversationId]);

  useLayoutEffect(() => {
    controllerRef.current?.schedule();
  });

  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'f') {
        event.preventDefault();
        setSearchOpen(true);
      }
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, []);

  useEffect(() => {
    if (!searchQuery) return;
    const match = items.find((it) => it.content.includes(searchQuery));
    if (!match) return;
    return controllerRef.current?.navigate(match.id, () => {});
  }, [searchQuery]);

  return (
    <Profiler
      id="panel"
      onRender={(_id, _phase, ms) => {
        stats.commits++;
        stats.renderMs += ms;
      }}
    >
      <div className="message-scroll" data-catalog-rev={catalogRevision}>
        {searchOpen ? (
          <div className="chat-search-bar">
            <input
              type="search"
              role="searchbox"
              value={searchQuery}
              onChange={(e) => setSearchQuery(e.target.value)}
            />
          </div>
        ) : null}
        <div
          ref={viewportRef}
          data-radix-scroll-area-viewport=""
          tabIndex={0}
          role="log"
        >
          <div>
            {items.map((it) =>
              it.type === 'thought' ? (
                <ThoughtRow key={it.key} item={it} />
              ) : (
                <div key={it.key} className="qa-row" data-timeline-anchor-id={it.id}>
                  {renderMarkdownBlocks(it.content, searchQuery)}
                  <div className="session-message-actions">
                    <button type="button">Copy</button>
                    <button type="button">Pin</button>
                  </div>
                </div>
              ),
            )}
          </div>
        </div>
        {!following ? (
          <button
            type="button"
            className="session-jump-latest"
            onClick={() => controllerRef.current?.followLatest()}
          >
            Jump to latest
          </button>
        ) : null}
      </div>
    </Profiler>
  );
}

Object.assign(window, { transcript });
createRoot(document.getElementById('root')!).render(<TranscriptQaApp />);
