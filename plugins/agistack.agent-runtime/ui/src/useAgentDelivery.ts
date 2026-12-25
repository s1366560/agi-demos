import { useCallback, useEffect, useRef } from 'react';
import { useRecovery } from './recovery';
import { remoteTracking, rememberRemote } from './remoteDelivery';
import { receiptPath } from './ReviewInbox';
import type { LocalOperation } from '@agistack/plugin-ui-sdk';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { ClientWireCommand } from '@agistack/plugin-contracts/generated/ClientWireCommand';
import type { FailureInfo } from '@agistack/plugin-contracts/generated/FailureInfo';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { SessionEventDto } from '@agistack/plugin-contracts/generated/SessionEventDto';
import type { ServerWireFrame } from '@agistack/plugin-contracts/generated/ServerWireFrame';
import type { SessionSocket } from './ports';
import { getSessionStoreResetEpoch, useSessionStore } from './sessionStore';
import { discardedSteerId } from './sessionStreamHelpers';
import type { AgentRuntimeClient } from './agentRuntimeClient';

const state = useSessionStore.getState;

export function lastContinuous(events: readonly Pick<SessionEventDto, 'seq'>[]) {
  let last: number | undefined;
  for (const event of events) {
    if (last !== undefined && event.seq <= last) continue;
    if (last !== undefined && event.seq > last + 1) break;
    last = event.seq;
  }
  return last;
}
export function useAgentDelivery(sdk: PluginUiSdk, client: AgentRuntimeClient,
  socket: React.RefObject<SessionSocket | null>, active: string | null, online: boolean) {
  const owner = useRecovery();
  const mounted = useRef(false);
  const attempts = useRef(new Map<string, {
    sid: string;
    stop: () => void;
    retry: (failure?: FailureInfo) => boolean;
  }>());
  const syncing = useRef(new Set<string>());
  const stopping = useRef(new Set<string>());
  const timers = useRef(new Set<() => void>());
  const watch = useCallback((sid: string, id: string, stop: () => void) => {
    const dispose = () => {
      remove();
      timers.current.delete(dispose);
      stop();
    };
    const remove = owner(sid).onForget(other => {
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
    if (frame.wire === 'error' && frame.operation_id && frame.session_id) {
      const attempt = attempts.current.get(frame.operation_id);
      if (attempt?.sid === frame.session_id && attempt.retry(frame.failure)) return;
    }
    if (frame.wire === 'session_event' || frame.wire === 'projection') {
      const sid = frame.session_id;
      const events = state().eventsBySession[sid] ?? [];
      const last = events.at(-1)?.seq;
      if (frame.wire === 'session_event') {
        const p = frame.event.payload;
        if (p?.type === 'user_message' && p.data?.message_id?.startsWith('op-')) {
          void owner(sid).forget(p.data.message_id.slice(3));
        }
        const discarded = discardedSteerId(frame.event);
        if (discarded && state().pendingInputsBySession[sid]?.some(item =>
            item.placement === 'steering' && item.operationId === discarded)) {
          void owner(sid).forget(discarded);
        }
        if (last !== undefined && frame.event.seq > last + 1) void refresh(sid);
      } else if (frame.snapshot.event_count > events.length) void refresh(sid);
    }
    state().ingestWireFrame(frame);
  }, [owner, refresh]);

  const reconcile = useCallback(async (sid: string, op: LocalOperation, currentRun: () => boolean,
    retry: (delay: number) => void, attempt: number) => {
    const storage = owner(sid);
    const resolved = () => state().eventsBySession[sid]?.some(e =>
      (e.payload.type === 'user_message' && e.payload.data.message_id === 'op-' + op.id) ||
      (op.kind === 'steer' && discardedSteerId(e) === op.id));
    if (resolved()) return storage.forget(op.id);
    let receipt: OperationReceipt | undefined;
    try {
      receipt = await sdk.routes.fetch<OperationReceipt>(
        receiptPath(sid,op.id));
    } catch { /* A failed lookup cannot prove non-delivery. */ }
    if (!currentRun()) return;
    if (resolved()) return storage.forget(op.id);
    const previous = state().pendingInputsBySession[sid]?.find(item => item.id === op.id)?.remote;
    const remote = remoteTracking(op,sid,receipt,state().sessionSummaries[sid]?.created_at_ms,previous);
    if (remote) {
      // Show the verified status immediately. Recovery writes and forgets are
      // serialized per session, so a later Stop tracking always wins.
      void rememberRemote(storage,op);
    } else if (op.kind === 'send' && attempt === 0) {
      // An early probe may precede the journal commit. Keep the normal
      // local acknowledgement window and never submit another command.
      return retry(8500);
    } else if (op.kind === 'send' && attempt < 20 && receipt?.operation_id === op.id &&
        receipt.session_id === sid && !receipt.task_id && !receipt.successor_id &&
        ['accepted','running','pending'].includes(receipt.status)) {
      // A cloud POST may still be running. Its task ID is assigned when
      // routing finishes. A matching local frame cancels this timer.
      return retry(Math.min(1500 * 2 ** attempt, 15000));
    } else if (receipt && receipt.operation_id === op.id && receipt.session_id === sid &&
        ['cancel','approval'].includes(op.kind) && receipt.status === 'rejected') {
      state().clearPendingInput(sid, op.id);
      return storage.forget(op.id);
    } else if (receipt && receipt.operation_id === op.id && receipt.session_id === sid &&
        ['accepted','running','completed','cancelled','failed','awaiting_user'].includes(receipt.status)) {
      await refresh(sid);
      if (!currentRun()) return;
      if (resolved() || (['cancel','approval'].includes(op.kind) &&
          ['failed','cancelled','completed','awaiting_user'].includes(receipt.status))) {
        state().clearPendingInput(sid, op.id);
        return storage.forget(op.id);
      }
    }
    const remoteTask = remote?.task_id;
    const current = state().pendingInputsBySession[sid] ?? [];
    if (!current.some(p => p.id === op.id)) {
      state().addPendingInput(sid, {
        id:op.id, operationId:op.id, text:op.text ?? '', attachmentIds:op.attachmentIds ?? [],
        placement:op.kind === 'steer' ? 'steering' : 'turn', deferred:true, remote, remoteTask, createdAtMs:Date.now(),
      });
    } else {
      useSessionStore.setState(s => ({pendingInputsBySession:{...s.pendingInputsBySession,
        [sid]:current.map(p => p.id === op.id ? {...p,deferred:true,remote,remoteTask} : p)}}));
    }
  }, [owner, refresh, sdk]);

  const check = useCallback(async function check(sid: string, op: LocalOperation, attempt = 1) {
    let stopped = false;
    const dispose = watch(sid, op.id, () => { stopped = true; });
    const epoch = getSessionStoreResetEpoch();
    const currentRun = () => !stopped && mounted.current && state().activeSessionId === sid &&
      epoch === getSessionStoreResetEpoch();
    try {
      // An earlier entry in the reconnect batch may have been awaiting I/O
      // while this one was stopped. Never revive it from the stale batch.
      const saved = await owner(sid).load();
      const original = saved.operations.find(item => item.id === op.id);
      if (currentRun() && original) await reconcile(sid,original,currentRun,delay => {
        const timer = setTimeout(() => {
          clear();
          if (state().activeSessionId === sid && epoch === getSessionStoreResetEpoch()) {
            void check(sid,original,attempt + 1);
          }
        },delay);
        const clear = watch(sid,op.id,() => clearTimeout(timer));
      },attempt);
    } finally { dispose(); }
  }, [owner,watch,reconcile]);

  useEffect(() => {
    for (const attempt of attempts.current.values()) {
      if (!online || attempt.sid !== active) attempt.stop();
    }
    if (!active || !online) return;
    let cancelled = false;
    void owner(active).load().then(async saved => {
      for (const op of saved.operations) {
        if (cancelled) return;
        await check(active,op);
      }
    });
    return () => { cancelled = true; };
  }, [owner,active,online,check]);

  const send = useCallback(async (sid: string, op: LocalOperation) => {
    const storage = owner(sid);
    if (op.kind === 'remote') return false;
    const ws = socket.current;
    const pending = attempts.current;
    // Double clicks must not queue distinct cancellations for the same live turn.
    const stopKey = op.kind === 'cancel' ? JSON.stringify([sid,op.turn]) : undefined;
    if (stopKey) {
      if (stopping.current.has(stopKey)) return false;
      stopping.current.add(stopKey);
      for (const attempt of pending.values()) if (attempt.sid === sid) attempt.stop();
    }
    let saved = false;
    try { saved = await storage.remember(op, true); }
    finally {
      if (stopKey && (!saved || !mounted.current)) stopping.current.delete(stopKey);
    }
    if (!saved) return false;
    if (!mounted.current) return true;
    if (op.kind !== 'cancel') state().addPendingInput(sid, {
      id:op.id, operationId:op.id, text:op.text ?? '', placement:op.kind === 'steer' ? 'steering' : 'turn',
      attachmentIds:op.attachmentIds ?? [],createdAtMs:Date.now(),
    });
    const base = {session_id:sid, operation_id:op.id};
    const command: ClientWireCommand = op.kind === 'cancel' ? { ...base,type:'cancel',expected_turn:op.turn }
      : op.kind === 'steer' ? {...base,type:'steer',message:op.text ?? '',expected_turn:op.turn}
      : {...base,type:'send_message',message:op.text ?? '',preset_id:op.preset ?? null,attachment_ids:[...(op.attachmentIds ?? [])]};
    let sent = false;
    let stopped = false;
    let timer:ReturnType<typeof setTimeout> | undefined;
    let transmitting = false;
    let rejection:FailureInfo | undefined;
    const reconcileLater = () => {
      clear();
      if (mounted.current && state().activeSessionId === sid) void check(sid,op,sent && op.kind === 'send' ? 0 : 1);
    };
    const clear = watch(sid,op.id,() => {
      stopped = true;
      clearTimeout(timer);
      pending.delete(op.id);
      if (stopKey) stopping.current.delete(stopKey);
    });
    // Install both listeners before contacting the Host. A receipt, socket
    // close or cancellation can race the asynchronous transport response.
    const transmit = async (first:boolean) => {
      transmitting = true;
      try { sent = !!ws && socket.current === ws && await ws.send(command); }
      catch { sent = false; }
      transmitting = false;
      if (stopped) return;
      if (!sent) pending.delete(op.id);
      clearTimeout(timer);
      timer = setTimeout(reconcileLater,sent ? (first && op.kind === 'send' ? 1500 : 10000) : 0);
      const early = rejection;
      rejection = undefined;
      if (early && sent) pending.get(op.id)?.retry(early);
    };
    if (ws && (op.kind === 'send' || op.kind === 'steer')) {
      const rejected = new Set<string>();
      let waiting = false;
      const live = () => mounted.current && state().activeSessionId === sid &&
        socket.current === ws && state().pendingInputsBySession[sid]?.some(input => input.operationId === op.id);
      // Only an explicit pre-admission rejection can retry the exact in-memory
      // command. A dropped socket, lost acknowledgement or remount only reconciles.
      pending.set(op.id,{sid,stop:clear,retry:failure => {
        if (failure?.domain !== 'plugin' || failure.code !== 'PLUGIN_UPDATING' ||
          failure.operation_id !== op.id || failure.effect !== 'none' ||
          !failure.actions.includes('retry_safe') || !failure.diagnostic_id || !live() ||
          (failure.retry_after_ms ?? 0) > 10000) {
          clearTimeout(timer);
          pending.delete(op.id);
          timer = setTimeout(reconcileLater, 10000);
          return false;
        }
        if (waiting || rejected.has(failure.diagnostic_id)) return true;
        if (rejected.size >= 6) return false;
        if (transmitting) {
          rejection ??= failure;
          return true;
        }
        const delay = Math.max(failure.retry_after_ms ?? 0, Math.min(10000, 1000 * 2 ** rejected.size));
        rejected.add(failure.diagnostic_id);
        clearTimeout(timer);
        waiting = true;
        timer = setTimeout(() => {
          waiting = false;
          if (!live()) return clear();
          void transmit(false);
        }, delay);
        return true;
      }});
    }
    await transmit(true);
    return true;
  }, [owner, socket, check, watch]);
  return {send, ingest, owner};
}
