import type { MessageFile } from '../web/chat/MessageFileList';
import { uploadAttachment, type UploadedAttachment } from './uploadAttachment';
import { PAGE } from './useInteractions';
import {
  applyAssistantStreamFrame,
  applySessionSnapshot,
  INITIAL_SIGNED_PROJECTION_STATE,
  upsertLiveToolCard,
  type AssistantStreamFrame,
  type SessionProjectionsSnapshot,
  type SignedProjectionState,
  type ToolCardProjection,
} from './sessionProjections';
import { useEffect, useRef, useState } from 'react';
import type { ExecutionSummary } from '@memstack/agent-page-adapter';
import {
  invokeAgentRpc,
  type AgentRpcCommandId,
  type AgentRpcCommandInputMap,
} from './generatedAgentRpc';
import type {
  RichPageContext,
  RichPageRuntime,
} from '../../../../../sdk/memstack-plugin-sdk/src/pageRuntime';

export type Target = 'cloud' | 'local';
export interface Conversation {
  id: string;
  title: string;
  execution_target: Target;
  workspace_id?: string;
  local_root_label?: string;
  created_at?: string;
  updated_at?: string;
}
export interface Message {
  timestamp?: number;
  eventTimeUs?: number;
  eventCounter?: number;
  files?: MessageFile[];
  /** Steps, calls, tokens and cost of a finished answer. */
  summary?: ExecutionSummary;
  id: string;
  role: 'user_message' | 'assistant_message';
  content: string;
}
/** Reasoning text of a turn, as the history and the turn stream report it. */
export interface Thought {
  id: string;
  content: string;
  timestamp?: number;
  eventTimeUs?: number;
  eventCounter?: number;
  /** Reasoning that streams in has no position yet: it follows the events read when it arrived. */
  after?: [time: number, counter: number];
}
type Cursor = { before_time_us: number; before_counter: number };
type Run =
  | { target: 'cloud'; id: string; revision: number; conversation: string }
  | { target: 'local'; conversation: string; key: string };
const sdk = window.memstack;
const command = <T, K extends AgentRpcCommandId = AgentRpcCommandId>(
  name: K,
  payload: AgentRpcCommandInputMap[K],
  options?: Parameters<RichPageRuntime['invoke']>[2]
) => invokeAgentRpc<K, T>(name, payload, options, sdk);

export function useChat(
  scope: RichPageContext,
  /** The last position among the events the page has read, to place streaming reasoning. */
  latest?: () => [number, number] | undefined,
) {
  const local = scope.platform === 'desktop-renderer';
  const hasDevice = local && scope.deviceTools.includes('local_chat');
  const [list, setList] = useState<Conversation[]>([]);
  const query = new URLSearchParams(scope.search);
  const workspace = query.get('workspaceId');
  const segment = scope.pathname.match(/\/(?:agent-workspace|agent\/chat)\/([^/]+)\/?$/)?.[1];
  const linked = query.get('conversationId') || (segment ? decodeURIComponent(segment) : null);
  const linkedNow = useRef(linked);
  linkedNow.current = linked;
  const [selected, setSelected] = useState(linked ?? '');
  const [messages, setMessages] = useState<Message[]>([]);
  const [thoughts, setThoughts] = useState<Thought[]>([]);
  const [projection, setProjection] = useState<SignedProjectionState>(
    INITIAL_SIGNED_PROJECTION_STATE
  );
  const [interactionSignal, setInteractionSignal] = useState(0);
  const [draft, setDraft] = useState('');
  const [files, setFiles] = useState<UploadedAttachment[]>([]);
  const [target, setTarget] = useState<Target>(local ? 'local' : 'cloud');
  const [error, setError] = useState('');
  const [busy, setBusy] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [run, setRun] = useState<Run>();
  // Whether a turn is writing: reasoning or an answer of it arrives. A turn of the
  // page writes from its start; one the page follows writes from its first arrival,
  // and a turn that waits for a decision runs without writing.
  const [writing, setWriting] = useState(false);
  const [cursor, setCursor] = useState<Cursor>();
  const [loading, setLoading] = useState(true);
  // Counts the reads that start a history over, so what was read before them is dropped.
  const [page, setPage] = useState(0);
  const pages = useRef(0);
  // The history a turn of this page reloaded at its end needs no follow.
  const ownPage = useRef(-1);
  const following = useRef<AbortController | null>(null);
  const locked = useRef(false),
    reading = useRef(false),
    revision = useRef(0);
  const pending = useRef<{ id: string; text: string; key: string } | null>(null);
  // The conversation the page holds without reading its history, as one it has just
  // created. Its address arrives while a turn runs, and reads nothing again.
  const held = useRef('');
  const label = (en: string, zh: string) => (scope.locale.startsWith('zh') ? zh : en);
  const selectedRow = list.find((row) => row.id === selected);
  const writable = !!selectedRow && (selectedRow.execution_target === 'cloud' || hasDevice);
  function report(cause: unknown) {
    const message = cause instanceof Error ? cause.message : String(cause);
    if (message.includes('device_local_workspace_required'))
      setError(
        label(
          'Choose a workspace in device settings before sending.',
          '请先在设备设置中选择工作目录。'
        )
      );
    else if (
      message.includes('device_plugin_installation_required') ||
      message.includes('device_plugin_grant_')
    )
      setError(
        label(
          'Approve this Agent release in device settings. ',
          '请在设备设置中批准当前 Agent 版本。'
        ) + message
      );
    else setError(message);
  }
  const heading = label('New conversation', '新会话');

  async function read(
    id: string,
    before?: Cursor,
    targetForRead = list.find((row) => row.id === id)?.execution_target
  ) {
    const version = ++revision.current;
    setLoading(true);
    try {
      const page = await command<{
        messages: Message[];
        thoughts?: Thought[];
        before?: Cursor;
      }>('chat-history', {
        conversation_id: id,
        limit: PAGE,
        ...before,
      });
      const renderingFiles =
        targetForRead === 'cloud' &&
        scope.commands.includes('chat-interactions') &&
        page.messages.some((row) => row.role === 'user_message');
      const recorded = renderingFiles
        ? (
            await command<{ attachments: Record<string, MessageFile[]> }>('chat-interactions', {
              conversation_id: id,
              limit: PAGE,
              ...before,
              view: 'attachments',
            })
          ).attachments
        : {};
      if (version !== revision.current) return;
      if (!before) setPage(++pages.current);
      const rows = page.messages.map((row) => ({
        ...row,
        id: row.id ?? crypto.randomUUID(),
        files: recorded[row.id] ?? [],
      }));
      setMessages((old) => (before ? [...rows, ...old] : rows));
      setThoughts((old) => (before ? [...(page.thoughts ?? []), ...old] : (page.thoughts ?? [])));
      // Deleted history can leave an earlier page with nothing to show. That page ends
      // the history, so the transcript stops offering it.
      const emptied = !!before && !rows.length && !(page.thoughts ?? []).length;
      setCursor(emptied ? undefined : page.before);
    } finally {
      if (version === revision.current) setLoading(false);
    }
  }
  useEffect(() => {
    // The address caught up with a conversation the page holds already.
    if (linked && linked === held.current) return;
    const controller = new AbortController();
    following.current?.abort();
    // What was read before belongs to another conversation.
    revision.current++;
    void command<{ items: Conversation[] }>(
      'chat-list',
      {
        workbench: true,
        ...(linked ? { conversation_id: linked } : {}),
        ...(workspace ? { workspace_id: workspace } : {}),
      },
      { signal: controller.signal }
    )
      .then(({ items }) => {
        if (controller.signal.aborted) return;
        setList(items);
        if (linked && !items.some((row) => row.id === linked))
          throw new Error('conversation_unavailable');
        const id = linked;
        if (id) {
          setSelected(id);
          held.current = id;
          return read(id, undefined, items.find((row) => row.id === id)?.execution_target);
        }
        setLoading(false);
        return undefined;
      })
      .catch((err) => {
        if (!controller.signal.aborted) {
          setLoading(false);
          report(err);
        }
      });
    // A read that started stays: the address can change to the conversation it reads.
    return () => controller.abort();
  }, [linked, workspace, scope.projectId, scope.tenantId]);
  useEffect(
    () => () => {
      following.current?.abort();
      revision.current++;
    },
    []
  );

  async function perform(action: () => Promise<void>) {
    if (locked.current) return;
    locked.current = true;
    setBusy(true);
    setError('');
    try {
      await action();
    } catch (e) {
      report(e);
    } finally {
      locked.current = false;
      setBusy(false);
    }
  }
  async function createRow() {
    const row = await command<Conversation>('chat-create', {
      title: heading,
      ...(workspace ? { workspace_id: workspace } : {}),
      ...(local && target === 'local' ? { execution_target: 'local' } : {}),
    });
    revision.current++;
    setLoading(false);
    setList((old) => [row, ...old.filter((item) => item.id !== row.id)]);
    setSelected(row.id);
    setMessages([]);
    setThoughts([]);
    setProjection(INITIAL_SIGNED_PROJECTION_STATE);
    setFiles([]);
    setCursor(undefined);
    // The address names the conversation at once, and the page stays as it is: a
    // turn that starts now is not cut off. A host that cannot keep it mounts the
    // page again, and the turn is followed from there.
    held.current = row.id;
    void sdk.navigate(conversationPath(row.id), { keepMounted: true }).catch(() => {});
    return row;
  }
  function create() {
    return perform(async () => {
      await read((await createRow()).id);
    });
  }
  function conversationPath(id: string) {
    const scopedRoute = scope.pathname.match(
      /^(\/tenant\/[^/]+(?:\/project\/[^/]+)?\/agent-workspace)(?:\/|$)/
    );
    const base = scopedRoute?.[1] ?? '/agent/chat';
    const query = new URLSearchParams(scope.search);
    query.delete('conversationId');
    const search = query.toString();
    return base + '/' + encodeURIComponent(id) + (search ? '?' + search : '');
  }
  function rename(title: string) {
    return perform(async () => {
      const row = await command<{ title: string }>('chat-rename', {
        conversation_id: selected,
        title: title.trim(),
      });
      setList((old) =>
        old.map((item) => (item.id === selected ? { ...item, title: row.title } : item))
      );
    });
  }
  function attachFiles(items: File[]) {
    return perform(async () => {
      if (!items.length) return;
      if (files.length + items.length > 10)
        throw new Error(label('Attach up to 10 files.', '最多可添加 10 个附件。'));
      const row = selectedRow ?? (await createRow());
      if (row.execution_target !== 'cloud')
        throw new Error(label('Select a cloud conversation', '请选择云端会话'));
      for (const file of items) {
        const item = await uploadAttachment(row.id, file, (payload) =>
          command('chat-upload', payload)
        );
        setFiles((old) => [...old, item]);
      }
    });
  }
  function attach(file: File) {
    return attachFiles([file]);
  }
  type StreamEvent = {
    type: string;
    run_id?: string;
    revision?: number;
    text?: string;
    call_id?: string;
    name?: string;
    turn?: number;
    step?: number;
    status?: ToolCardProjection['status'];
    is_error?: boolean;
    view?: ToolCardProjection['view'];
    ptc_dispatches?: ToolCardProjection['ptc_dispatches'];
    snapshot?: SessionProjectionsSnapshot;
    frame?: AssistantStreamFrame;
    event_type?: string;
  };
  /** What the page shows of a running turn, from what a turn or a follow streams. */
  function show(event: StreamEvent, conversation: string, answer: string) {
    if (event.type === 'accepted' && event.run_id && typeof event.revision === 'number') {
      setRun({ target: 'cloud', conversation, id: event.run_id, revision: event.revision });
      setProjection((prev) =>
        applyAssistantStreamFrame(prev, { frame: 'start', turn: 1, step: 1 })
      );
    }
    if (written(event)) setWriting(true);
    if (event.type === 'thought' && typeof event.text === 'string') {
      const text = event.text;
      // Reasoning arrives one piece at a time ahead of the answer it leads to.
      const after = latest?.();
      setThoughts((old) => [
        ...old,
        { id: crypto.randomUUID(), content: text, ...(after ? { after } : {}) },
      ]);
      setProjection((prev) =>
        applyAssistantStreamFrame(prev, {
          frame: 'chunk',
          turn: prev.snapshot?.current_turn ?? 1,
          step: 1,
          delta: { kind: 'thinking_delta', text },
        })
      );
    }
    if (
      (event.type === 'assistant_message' || event.type === 'text_delta') &&
      typeof event.text === 'string'
    ) {
      const text = event.text;
      setMessages((old) => {
        const last = old.at(-1),
          base = last?.id === answer ? last.content : '';
        const next: Message = {
          id: answer,
          role: 'assistant_message',
          content: event.type === 'text_delta' ? base + text : text,
        };
        return [...(last?.id === answer ? old.slice(0, -1) : old), next];
      });
      if (event.type === 'text_delta') {
        setProjection((prev) =>
          applyAssistantStreamFrame(prev, {
            frame: 'chunk',
            turn: prev.snapshot?.current_turn ?? 1,
            step: 1,
            delta: { kind: 'text_delta', text },
          })
        );
      }
    }
    if (event.type === 'tool_card' && event.call_id && event.name) {
      const card: ToolCardProjection = {
        call_id: event.call_id,
        name: event.name,
        turn: event.turn ?? 1,
        step: event.step ?? 1,
        status: event.status ?? 'running',
        is_error: Boolean(event.is_error),
        view: event.view ?? null,
        ptc_dispatches: event.ptc_dispatches ?? [],
      };
      setProjection((prev) => upsertLiveToolCard(prev, conversation, card));
      setInteractionSignal((n) => n + 1);
    }
    if (event.type === 'session_projection_snapshot' && event.snapshot) {
      const snap = event.snapshot;
      setProjection((prev) => applySessionSnapshot(prev, snap));
      setInteractionSignal((n) => n + 1);
    }
    if (event.type === 'assistant_stream_frame' && event.frame) {
      const frame = event.frame;
      setProjection((prev) => applyAssistantStreamFrame(prev, frame));
    }
    if (event.type === 'interaction_event') {
      setInteractionSignal((n) => n + 1);
    }
  }
  function written(event: StreamEvent) {
    return ['thought', 'assistant_message', 'text_delta'].includes(event.type);
  }
  /**
   * Follow the turn that is running in a conversation when the page is opened,
   * from the last position it has read. The original workbench does the same.
   */
  async function follow(id: string, from: [number, number]) {
    if (!scope.commands.includes('chat-follow')) return;
    following.current?.abort();
    const controller = new AbortController();
    following.current = controller;
    const answer = crypto.randomUUID();
    let accepted = false;
    try {
      await command(
        'chat-follow',
        { conversation_id: id, from_time_us: from[0], from_counter: from[1] },
        {
          signal: controller.signal,
          onEvent(raw) {
            if (controller.signal.aborted) return;
            const event = raw as StreamEvent;
            if (event.type === 'accepted') accepted = true;
            show(event, id, answer);
          },
        }
      );
    } catch (error) {
      if (!controller.signal.aborted) report(error);
    } finally {
      // What the page followed writes no more, whichever way the following ended.
      if (following.current === controller) {
        following.current = null;
        setWriting(false);
      }
      if (!controller.signal.aborted) {
        setRun((current) => (current?.conversation === id ? undefined : current));
        if (accepted) {
          await read(id);
          ownPage.current = pages.current;
        }
      }
    }
  }
  function send(prompt?: string, skill?: string) {
    return perform(async () => {
      const text = (prompt ?? draft).trim();
      if (!text || ((selectedRow?.execution_target ?? target) === 'local' && !hasDevice)) return;
      const row = selectedRow ?? (await createRow());
      if (row.execution_target === 'local' && !hasDevice) {
        throw new Error(
          label(
            'Open the desktop app and approve this release to send to a device.',
            '请在桌面应用批准当前版本后发送到本机。'
          )
        );
      }
      const conversation = row.id;
      setWriting(true);
      try {
        if (row.execution_target === 'local') {
          if (pending.current?.id !== conversation || pending.current.text !== text)
            pending.current = {
              id: conversation,
              text,
              key: crypto.randomUUID(),
            };
          const key = pending.current.key;
          setRun({ target: 'local', conversation, key });
          const result = (await sdk.device('local_chat', {
            action: 'execute',
            conversation_id: conversation,
            idempotency_key: key,
            message: text,
          })) as {
            executed?: boolean;
            sync?: string;
            status?: string;
            detail?: string;
          };
          if (result.executed || result.sync === 'synced' || result.status === 'cancelled') {
            pending.current = null;
            setDraft('');
          }
          setError([result.status, result.sync, result.detail].filter(Boolean).join(' · '));
        } else {
          const id = crypto.randomUUID();
          setMessages((old) => [
            ...old,
            {
              id: crypto.randomUUID(),
              role: 'user_message',
              content: text,
              files,
            },
          ]);
          await command(
            files.length ? 'chat-attached-turn' : 'chat-turn',
            {
              conversation_id: conversation,
              message: text,
              ...(skill ? {forced_skill_name:skill} : {}),
              ...(files.length ? { attachment_ids: files.map((file) => file.id) } : {}),
              message_id: crypto.randomUUID(),
            },
            {
              onEvent(raw) {
                const event = raw as StreamEvent;
                show(event, conversation, id);
                if (event.type === 'accepted') {
                  setDraft('');
                  setFiles([]);
                }
              },
            }
          );
        }
      } catch (error) {
        await read(conversation).catch(() => {});
        throw error;
      } finally {
        setRun(undefined);
        setWriting(false);
        setStopping(false);
      }
      await read(conversation);
      setInteractionSignal((n) => n + 1);
      setProjection((prev) =>
        applyAssistantStreamFrame(prev, {
          frame: 'end',
          turn: prev.snapshot?.current_turn ?? 1,
          step: 1,
          interrupted: false,
        })
      );
      ownPage.current = pages.current;
      // The address of the first turn of a conversation, when it did not follow at once.
      if (!linkedNow.current)
        await sdk.navigate(conversationPath(conversation), { replace: true, keepMounted: true });
    });
  }
  async function stop() {
    if (!run || stopping) return;
    setStopping(true);
    try {
      if (run.target === 'cloud')
        await command('chat-cancel', {
          conversation_id: run.conversation,
          run_id: run.id,
          expected_revision: run.revision,
        });
      else
        await sdk.device('local_chat', {
          action: 'stop',
          conversation_id: run.conversation,
          idempotency_key: run.key,
        });
    } catch (e) {
      report(e);
    } finally {
      setStopping(false);
    }
  }
  async function older() {
    if (!selected || !cursor || reading.current || busy) return;
    reading.current = true;
    try {
      await read(selected, cursor);
    } catch (e) {
      report(e);
    } finally {
      reading.current = false;
    }
  }
  function choose(id: string) {
    if (busy || selected === id) return;
    void perform(async () => {
      await sdk.navigate(conversationPath(id), { keepMounted: true });
      // The page holds this conversation, so the address that follows reads nothing again.
      held.current = id;
      setSelected(id);
      setMessages([]);
      setThoughts([]);
      setProjection(INITIAL_SIGNED_PROJECTION_STATE);
      setFiles([]);
      setDraft('');
      following.current?.abort();
      await read(id);
    });
  }
  return {
    label,
    files,
    attach,
    attachFiles,
    removeFile: (id: string) => setFiles((old) => old.filter((file) => file.id !== id)),
    list,
    selected,
    selectedRow,
    messages,
    thoughts,
    projection,
    interactionSignal,
    draft,
    setDraft,
    target,
    setTarget,
    local,
    hasDevice,
    busy,
    loading,
    report,
    run,
    stopping,
    writing,
    error,
    cursor,
    page,
    writable,
    create,
    rename,
    send,
    follow,
    ownPage: ownPage.current,
    stop,
    older,
    choose,
    refresh: () => selected && perform(() => read(selected)),
  };
}
export type Chat = ReturnType<typeof useChat>;
