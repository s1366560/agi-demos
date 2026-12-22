import { useEffect, useLayoutEffect, useMemo, useRef, useState, type MutableRefObject } from 'react';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { PendingToolReview } from '@agistack/plugin-contracts/generated/PendingToolReview';
import { useI18n, type HostRuntimeBridgeApi, type PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { ReviewInbox, pending, receiptPath, type ShownReview } from './ReviewInbox';
import { useSessionStore } from './sessionStore';
import { assembleTimeline, type TimelineTurn } from './timeline/timelineAssembler';
import { isUnknownToolOutcome } from './timeline/timelineExtractors';
import type { ReviewTarget } from './timeline/reviewFocus';

type Load = (sid:string) => Promise<void>;
type Target = ReviewTarget & {sid:string; turn:number};
type Select = (sid:string, ready?:()=>void) => Promise<void>;
export interface ReviewState {
  inbox: ReviewInbox;
  target?: Target;
  receipts: Map<string, OperationReceipt>;
  check: number;
}

function shownIn(turn: TimelineTurn): ShownReview[] {
  return turn.uncertainTool ? turn.items.flatMap(group => group.kind === 'process_group'
    ? group.tools.flatMap(tool => tool.reviewOperationId && tool.resultSeq != null
      ? [{id:tool.reviewOperationId, turn:tool.resultTurn ?? turn.turn, seq:tool.resultSeq, call:tool.callId, step:tool.step}] : [])
    : []) : [];
}

/** A page may start between the tool result, its call and its binding. Use the same
 * assembler as chat so absorbed turns are located by their actual displayed number. */
export async function findToolRecord(item:PendingToolReview, load:Load, current:()=>boolean) {
  const sid = item.session_id;
  let previous = Infinity;
  while (current()) {
    const state = useSessionStore.getState();
    const created = state.sessionSummaries[sid]?.created_at_ms;
    if (state.activeSessionId !== sid || (created != null && created !== item.session_created_at_ms)) return;
    const events = state.eventsBySession[sid] ?? [];
    const oldest = events[0]?.seq;
    if (oldest == null || oldest >= previous) return;
    if (oldest <= item.seq) {
      const event = events.find(e => e.seq === item.seq)?.payload;
      if (event?.type !== 'tool_result' || event.data.turn !== item.turn ||
        event.data.step !== item.step || event.data.call_id !== item.call_id) return;
      const turn = assembleTimeline(events).find(t => shownIn(t).some(r =>
        r.id === item.operation_id && r.turn === item.turn && r.seq === item.seq));
      if (turn) return turn.turn;
    }
    if (!state.hasMoreEventsBySession[sid]) return;
    previous = oldest;
    await load(sid);
  }
}

const receiptKey = (sid:string, id:string) => JSON.stringify([sid,id]);

export function useReviewNotifications(
  sdk:PluginUiSdk, host:HostRuntimeBridgeApi, selection:MutableRefObject<number>,
  select:Select, older:Load,
) {
  const zh = useI18n().locale === 'zh-CN';
  const [state, set] = useState<ReviewState>();
  // Session scoped plugins change the host action objects as they mount. They
  // do not change the authority or lifetime of this page provider's inbox.
  const navigation = useRef({host, select, older});
  useLayoutEffect(() => { navigation.current = {host, select, older}; }, [host, select, older]);
  useLayoutEffect(() => {
    let mounted = true;
    const inbox = new ReviewInbox(sdk, zh, async (item, current) => {
      const {host, select} = navigation.current;
      if (!mounted || host.isViewActive?.() === false) return false;
      host.navigate('agistack.agent-runtime:chat');
      let hydrated = false;
      const wait = select(item.session_id,()=>{ hydrated=true; });
      const selected = selection.current;
      await wait;
      const valid = () => mounted && current() && selected === selection.current && host.isViewActive?.() !== false;
      if (!hydrated || !valid()) return false;
      const turn = await findToolRecord(item, id => navigation.current.older(id), valid);
      if (turn == null || !valid()) return false;
      const target = {sid:item.session_id, turn, step:item.step, seq:item.seq, callId:item.call_id,
        operationId:item.operation_id, token:crypto.randomUUID()};
      set(prev => prev && {...prev,target});
      return true;
    }, receipt => {
      if (!mounted) return;
      set(prev => {
        if (!prev || prev.inbox !== inbox) return prev;
        if (!receipt?.session_id) return {...prev,check:prev.check+1};
        if (receipt.session_id !== useSessionStore.getState().activeSessionId) return prev;
        const k = receiptKey(receipt.session_id,receipt.operation_id);
        if (prev.receipts.get(k) === receipt) return prev;
        return {...prev,receipts:new Map(prev.receipts).set(k, receipt)};
      });
    }, ()=>selection.current);
    set({inbox,check:0,receipts:new Map()});

    let timer: ReturnType<typeof setTimeout> | undefined;
    const refresh = () => {
      clearTimeout(timer);
      timer = setTimeout(()=>void inbox.scan(), 120);
    };
    const online = () => { if (document.visibilityState !== 'hidden') refresh(); };
    const unsubscribe = useSessionStore.subscribe((next, prev) => {
      if (next.activeSessionId !== prev.activeSessionId) {
        set(old => old && {...old,receipts:new Map(),target:undefined});
      }
      if (prev.sessionSummaries !== next.sessionSummaries || prev.sessions !== next.sessions) {
        const remaining = new Set(next.sessions);
        for (const id of prev.sessions) {
          const prior = prev.sessionSummaries[id]?.created_at_ms;
          const now = next.sessionSummaries[id]?.created_at_ms;
          if (!remaining.has(id) || (prior != null && now != null && prior !== now)) {
            inbox.forget(id);
            if (id === next.activeSessionId) set(old => old && {...old,receipts:new Map(),target:undefined});
            refresh();
          }
        }
      }
      if (next.wsConnected && !prev.wsConnected) refresh();
      if (next.eventsBySession === prev.eventsBySession) return;
      for (const sid of Object.keys(next.eventsBySession)) {
        const list = next.eventsBySession[sid];
        const old = prev.eventsBySession[sid];
        if (list === old) continue;
        for (let i = list.length - 1; i >= 0 && list[i] !== old?.[i]; i--) {
          const payload = list[i].payload;
          if (payload.type === 'tool_result' && payload.data.is_error &&
            isUnknownToolOutcome(payload.data.error) && payload.data.error?.code !== 'TOOL_OUTCOME_UNKNOWN') {
            refresh();
            return;
          }
        }
      }
    });
    window.addEventListener('online',online);
    document.addEventListener('visibilitychange',online);
    // A host with pending-source support already scans before the provider mounts.
    if (!sdk.ui?.onPendingNotice) void inbox.scan();
    return () => {
      mounted = false;
      clearTimeout(timer);
      unsubscribe();
      window.removeEventListener('online',online);
      document.removeEventListener('visibilitychange',online);
      inbox.dispose();
    };
  },[sdk,zh,selection]);
  return state;
}

/** Only load receipts for visible unknown operations. This also works with old hosts
 * that cannot enumerate pending reviews. Ordinary turns incur no extra request. */
export function useVisibleReviews(
  reviews:ReviewState | undefined, sid:string|null, turns:TimelineTurn[], routes:PluginUiSdk['routes'],
) {
  const {inbox,check} = reviews ?? {};
  const fingerprint = useMemo(()=>JSON.stringify(turns.flatMap(shownIn)),[turns]);
  const shown = useMemo<ShownReview[]>(()=>JSON.parse(fingerprint),[fingerprint]);
  useLayoutEffect(()=>{
    if (!inbox) return;
    inbox.visible(sid,shown);
    return ()=>inbox.visible(null,[]);
  },[inbox,sid,shown]);
  useEffect(()=>{
    if (!sid || !inbox || !shown.length) return;
    const controller = new AbortController();
    const ids = [...new Set(shown.map(item=>item.id))];
    const read = async () => {
      while (!controller.signal.aborted && ids.length) {
        const id = ids.shift()!;
        try {
          const receipt: OperationReceipt = await routes.fetch<OperationReceipt>(receiptPath(sid,id),{signal:controller.signal});
          if (!controller.signal.aborted && receipt.session_id === sid && receipt.operation_id === id) {
            inbox.receive(receipt);
          }
        } catch {
          // The in-place manual check remains available, including on older hosts.
        }
      }
    };
    void Promise.all(Array.from({length:Math.min(ids.length,3)},read));
    return ()=>controller.abort();
  },[inbox,check,sid,shown,routes]);
  const receipt = (op:string) => sid ? reviews?.receipts.get(receiptKey(sid,op)) : undefined;
  const reviewPending = (turn:TimelineTurn) => {
    const items = shownIn(turn);
    return !items.length || items.some(item=>{
      const r = receipt(item.id);
      const review = r?.tool_reviews?.find(row=>row.seq === item.seq && row.turn === item.turn &&
        row.call_id === item.call && row.step === item.step) ??
        (r?.tool_reviews === undefined && items.length === 1 && r?.tool_review?.call_id === item.call
          ? r?.tool_review : undefined);
      return !review || pending(review);
    });
  };
  return {receipt, reviewPending, receive:inbox?.receive, target:sid && reviews?.target?.sid === sid ? reviews.target : undefined};
}
