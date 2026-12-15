import { useCallback, useContext, useEffect, useRef } from 'react';
import { RecoveryOwner, recoveryStore, type LocalOperation } from '@/host/useRecoveryStore';
import type { PluginUiSdk } from '@/host/PluginUiSdk';
import type { OperationReceipt } from '@/generated/OperationReceipt';
import type { SessionEventDto } from '@/generated/SessionEventDto';
import type { ServerWireFrame } from '@/generated/ServerWireFrame';
import type { AgiStackWsClient } from '@/services/httpBase';
import { useSessionStore } from './sessionStore';
import type { AgentRuntimeClient } from './agentRuntimeClient';

const state = useSessionStore.getState;
const plugin = 'agistack.agent-runtime';

export function lastContinuous(events: readonly SessionEventDto[]) {
  let last: number | undefined;
  for (const event of events) {
    if (last !== undefined && event.seq > last + 1) break;
    last = event.seq;
  }
  return last;
}
export function useAgentDelivery(sdk: PluginUiSdk, client: AgentRuntimeClient,
  socket: React.RefObject<AgiStackWsClient | null>, active: string | null, online: boolean) {
  const owner = useContext(RecoveryOwner);
  const mounted = useRef(false);
  const syncing = useRef(new Set<string>());
  const timers = useRef(new Set<() => void>());
  const watch = useCallback((sid: string, id: string, stop: () => void) => {
    const dispose = () => {
      remove();
      timers.current.delete(dispose);
      stop();
    };
    const remove = recoveryStore(owner,plugin,sid).onForget(other => {
      if (id === other) dispose();
    });
    timers.current.add(dispose);
    return dispose;
  }, [owner]);
  useEffect(() => {
    mounted.current = true;
    const scheduled = timers.current;
    return () => { mounted.current = false; scheduled.forEach(stop => stop()); scheduled.clear(); };
  }, [owner]);
  const refresh = useCallback(async (sid: string) => {
    if (syncing.current.has(sid)) return;
    syncing.current.add(sid);
    try {
      const [events, snapshot] = await Promise.all([client.getEvents(sid), client.getSnapshot(sid)]);
      if (mounted.current) state().hydrateSession(sid, events, snapshot);
    } catch { /* Keep the last verified snapshot. */ }
    finally { syncing.current.delete(sid); }
  }, [client]);

  const ingest = useCallback((frame: ServerWireFrame) => {
    if (frame.wire === 'session_event' || frame.wire === 'projection') {
      const sid = frame.session_id;
      const events = state().eventsBySession[sid] ?? [];
      const last = events.at(-1)?.seq;
      if (frame.wire === 'session_event') {
        const p = frame.event.payload;
        if (p?.type === 'user_message' && p.data?.message_id?.startsWith('op-')) {
          void recoveryStore(owner, plugin, sid).forget(p.data.message_id.slice(3));
        }
        if (last !== undefined && frame.event.seq > last + 1) void refresh(sid);
      } else if (frame.snapshot.event_count > events.length) void refresh(sid);
    }
    state().ingestWireFrame(frame);
  }, [owner, refresh]);

  const reconcile = useCallback(async (sid: string, op: LocalOperation, currentRun: () => boolean) => {
    const storage = recoveryStore(owner, plugin, sid);
    const echoed = () => state().eventsBySession[sid]?.some(e => e.payload.type === 'user_message'
      && e.payload.data.message_id === 'op-' + op.id);
    if (echoed()) return storage.forget(op.id);
    let receipt: OperationReceipt | undefined;
    try {
      receipt = await sdk.routes.fetch<OperationReceipt>(
        '/operations/' + encodeURIComponent(op.id) + '?session_id=' + encodeURIComponent(sid));
    } catch { /* A failed lookup cannot prove non-delivery. */ }
    if (!currentRun()) return;
    if (echoed()) return storage.forget(op.id);
    if (receipt && receipt.operation_id === op.id && receipt.session_id === sid &&
        ['accepted','running','completed','cancelled','failed','awaiting_user'].includes(receipt.status)) {
      await refresh(sid);
      if (!currentRun()) return;
      if (echoed() || (['cancel','approval'].includes(op.kind) &&
          ['failed','cancelled','completed'].includes(receipt.status))) {
        state().clearPendingInput(sid, op.id);
        return storage.forget(op.id);
      }
    }
    const current = state().pendingInputsBySession[sid] ?? [];
    if (!current.some(p => p.id === op.id)) {
      state().addPendingInput(sid, {
        id:op.id, operationId:op.id, text:op.text ?? '', attachmentIds:op.attachmentIds ?? [],
        placement:op.kind === 'steer' ? 'steering' : 'turn', deferred:true, createdAtMs:Date.now(),
      });
    } else {
      useSessionStore.setState(s => ({pendingInputsBySession:{...s.pendingInputsBySession,
        [sid]:current.map(p => p.id === op.id ? {...p,deferred:true} : p)}}));
    }
  }, [owner, refresh, sdk]);

  const check = useCallback(async (sid: string, op: LocalOperation) => {
    let stopped = false;
    const dispose = watch(sid, op.id, () => { stopped = true; });
    const currentRun = () => !stopped && mounted.current && state().activeSessionId === sid;
    try {
      // An earlier entry in the reconnect batch may have been awaiting I/O
      // while this one was stopped. Never revive it from the stale batch.
      const saved = await recoveryStore(owner,plugin,sid).load();
      if (currentRun() && saved.operations.some(item => item.id === op.id))
        await reconcile(sid,op,currentRun);
    } finally { dispose(); }
  }, [owner,watch,reconcile]);

  useEffect(() => {
    if (!active || !online) return;
    let cancelled = false;
    void recoveryStore(owner, plugin, active).load().then(async saved => {
      for (const op of saved.operations) {
        if (cancelled) return;
        await check(active,op);
      }
    });
    return () => { cancelled = true; };
  }, [owner,active,online,check]);

  const send = useCallback(async (sid: string, op: LocalOperation) => {
    const storage = recoveryStore(owner, plugin, sid);
    const ws = socket.current;
    if (!await storage.remember(op, true)) return false;
    if (!mounted.current) return true;
    if (op.kind !== 'cancel') state().addPendingInput(sid, {
      id:op.id, operationId:op.id, text:op.text ?? '', placement:op.kind === 'steer' ? 'steering' : 'turn',
      attachmentIds:op.attachmentIds ?? [],createdAtMs:Date.now(),
    });
    const base = {session_id:sid, operation_id:op.id};
    const sent = ws && socket.current === ws && ws.send(op.kind === 'cancel' ? { ...base,type:'cancel',expected_turn:op.turn }
      : op.kind === 'steer' ? {...base,type:'steer',message:op.text ?? '',expected_turn:op.turn}
      : {...base,type:'send_message',message:op.text ?? '',preset_id:op.preset ?? null,attachment_ids:op.attachmentIds ?? []});
    const timer = setTimeout(() => {
      clear();
      if (mounted.current && state().activeSessionId === sid) void check(sid,op);
    },sent ? 10000 : 0);
    const clear = watch(sid,op.id,() => clearTimeout(timer));
    return true;
  }, [owner, socket, check, watch]);
  return {send, ingest, owner};
}
