import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { PendingToolReview } from '@agistack/plugin-contracts/generated/PendingToolReview';
import type { PendingToolReviewPage } from '@agistack/plugin-contracts/generated/PendingToolReviewPage';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { useSessionStore } from './sessionStore';

export type ShownReview = { id: string; turn: number; seq: number; call?: string; step?: number };
type Jump = (item: PendingToolReview, current: () => boolean) => Promise<boolean>;
type Entry = { item: PendingToolReview; id: string; failed?: boolean };
const scope = (item: PendingToolReview) =>
  JSON.stringify([item.session_id, item.session_created_at_ms, item.operation_id]);
const key = (item: PendingToolReview) =>
  JSON.stringify([scope(item), item.turn, item.step, item.seq, item.call_id]);
const noticeId = (item: PendingToolReview) =>
  JSON.stringify([item.session_id,item.session_created_at_ms,item.operation_id,item.seq]);
const status = (err: unknown) => err && typeof err === 'object' && 'status' in err ? err.status : 0;
const incomplete = 'review-check-incomplete';
export const receiptPath = (sid:string, op:string) =>
  '/operations/' + encodeURIComponent(op) + '?session_id=' + encodeURIComponent(sid);

export function pending(review: { outcome?: string; tracking_stopped: boolean }) {
  return !review.tracking_stopped && (!review.outcome || review.outcome === 'uncertain');
}

/** Lives for one authorized SDK instance. No receipt or notification is written to browser storage. */
export class ReviewInbox {
  private readonly entries = new Map<string, Entry>();
  private readonly revisions = new Map<string, number>();
  private readonly forgotten = new Set<string>();
  private readonly retired = new Set<string>();
  private suspended = false;
  private readonly lifetime = new AbortController();
  private generation = 0;
  private request?: AbortController;
  private active: string | null = null;
  private shown: ShownReview[] = [];
  private serial = 0;
  private readonly detach?: () => void;

  constructor(
    private readonly sdk: PluginUiSdk,
    private readonly zh: boolean,
    private readonly jump: Jump,
    private readonly changed: (receipt?: OperationReceipt) => void,
    private readonly selection = () => 0,
  ) {
    this.date = new Intl.DateTimeFormat(zh ? 'zh-CN' : 'en', {
      month:'short',day:'numeric',hour:'2-digit',minute:'2-digit',
    });
    this.detach = sdk.ui?.onPendingNotice?.((id,revision)=>this.openPending(id,revision));
  }

  private readonly date: Intl.DateTimeFormat;

  visible(sid: string | null, shown: ShownReview[]) {
    this.active = sid;
    this.shown = shown;
    if (this.detach) return this.showing();
    for (const entry of this.entries.values()) this.publish(entry);
  }

  private here(item: PendingToolReview) {
    return this.active === item.session_id && this.shown.some(x =>
      x.id === item.operation_id && x.turn === item.turn && x.seq === item.seq);
  }

  private showing() {
    if (!this.detach || this.lifetime.signal.aborted) return;
    this.sdk.ui.showingPendingNotices?.([...this.entries.values()].flatMap(({item}) =>
      this.here(item) ? [noticeId(item)] : []));
  }

  /** Older hosts own only the transient SDK channel. On modern hosts the
   * authoritative list is read from the declared GET source, even while away. */
  private publish(entry: Entry) {
    if (this.detach) return;
    const { item, id, failed } = entry;
    const { zh } = this;
    const started = this.date.format(item.session_created_at_ms);
    this.sdk.ui?.publishNotice?.({
      id, sessionId: item.session_id, viewId: 'agistack.agent-runtime:chat',
      kind:'action_required', reason:'tool_outcome_unknown',
      suppressWhenVisible: !failed && this.here(item),
      context: zh ? started + ' 创建的会话' : 'Chat started ' + started,
      title: zh ? '工具执行结果未确认' : 'Tool outcome unconfirmed',
      detail: failed ? (zh ? '暂时无法定位，请重试' : 'Could not open the record. Try again.')
        : zh ? `第 ${item.turn} 轮 · 步骤 ${item.step} · 记录 ${item.seq}`
          : `Turn ${item.turn} · Step ${item.step} · Record ${item.seq}`,
      action: {id:'open_record',label: zh ? '查看记录' : 'View record', run: () => this.open(entry)},
    });
  }

  private put(item: PendingToolReview) {
    const previous = this.entries.get(key(item));
    if (previous && previous.item.revision >= item.revision) return;
    const entry = { item, id: previous?.id ?? 'tool-review-' + ++this.serial };
    this.entries.set(key(item), entry);
    this.publish(entry);
  }

  private remove(entry: Entry, resolved = false) {
    this.entries.delete(key(entry.item));
    if (!this.detach) this.sdk.ui?.withdrawNotice?.(entry.id, resolved ? 'resolved' : 'removed');
  }

  forget(sid?: string) {
    this.generation++;
    this.request?.abort();
    for (const entry of this.entries.values()) {
      if (!sid || entry.item.session_id === sid) this.remove(entry);
    }
    // Deleted sessions lose their summary immediately. A late manual read must
    // not republish the deleted instance, or lower the revision of another one.
    if (sid) this.forgotten.add(sid);
    else this.suspended = true;
    this.showing();
    this.changed();
  }

  dispose() {
    this.lifetime.abort();
    this.detach?.();
    this.forget();
    if (!this.detach) this.sdk.ui?.withdrawNotice?.(incomplete);
  }

  /** Merge only authoritative per-call conclusions. Legacy first-item receipts cannot settle siblings. */
  receive = (receipt: OperationReceipt) => {
    const { session_id, session_created_at_ms, operation_id, revision, tool_reviews } = receipt;
    if (this.lifetime.signal.aborted || this.suspended || !session_id || !operation_id) return;
    const created = useSessionStore.getState().sessionSummaries[session_id]?.created_at_ms;
    if (this.forgotten.has(session_id) && (created == null || created !== session_created_at_ms)) return;
    if (session_created_at_ms != null && created != null && session_created_at_ms !== created) return;
    if (session_created_at_ms != null && revision != null && tool_reviews) {
      const identity = { session_id, session_created_at_ms, operation_id, revision };
      const op = JSON.stringify([session_id, session_created_at_ms, operation_id]);
      if (this.retired.has(op) || (this.revisions.get(op) ?? -1) > revision) return;
      const updated = this.revisions.get(op) !== revision;
      this.revisions.set(op, revision);
      for (const review of tool_reviews) {
        const { turn, step, seq, call_id, outcome } = review;
        const item = {...identity, turn, step, seq, call_id, outcome};
        const entry = this.entries.get(key(item));
        if (pending(review)) this.put(item);
        else if (entry) this.remove(entry, true);
      }
      this.showing();
      if (this.detach && updated) this.sdk.ui.refreshPendingNotices?.();
    }
    this.changed(receipt);
  };

  private async openPending(id:string, revision:number) {
    const {signal} = this.lifetime;
    if (signal.aborted) return;
    const ref: unknown = JSON.parse(id);
    if (!Array.isArray(ref) || ref.length !== 4) throw Error();
    const [sid,born,op,seq] = ref;
    if (typeof sid !== 'string' || !sid || !Number.isSafeInteger(born) ||
      typeof op !== 'string' || !op || !Number.isSafeInteger(seq)) throw Error();
    const token = ++this.generation;
    const selection = this.selection();
    try {
      const receipt = await this.sdk.routes.fetch<OperationReceipt>(
        receiptPath(sid,op)+'&view=pending-notice',{method:'GET',signal});
      if (signal.aborted || this.generation !== token || this.selection() !== selection) return;
      if (receipt.session_id !== sid || receipt.operation_id !== op ||
          receipt.session_created_at_ms !== born || receipt.revision == null ||
          receipt.revision < revision || !receipt.tool_reviews?.some(r => r.seq === seq)) throw Error();
      this.receive(receipt);
      const entry = [...this.entries.values()].find(r => noticeId(r.item) === id);
      if (!entry) return;
      const current = () => !signal.aborted && token === this.generation && this.entries.has(key(entry.item));
      if (!(await this.jump(entry.item,current)) && current()) throw Error();
    } finally {
      if (!signal.aborted) this.sdk.ui.refreshPendingNotices?.();
    }
  }

  private async open(entry: Entry) {
    const {item} = entry;
    const {session_id: sid, operation_id: op} = item;
    if (this.lifetime.signal.aborted || this.entries.get(key(item)) !== entry) return;
    const token = ++this.generation;
    const selection = this.selection();
    const current = () => token === this.generation && !this.lifetime.signal.aborted &&
      this.entries.has(key(item));
    try {
      const receipt = await this.sdk.routes.fetch<OperationReceipt>(receiptPath(sid, op), {
        signal: this.lifetime.signal,
      });
      if (!current() || selection !== this.selection()) return;
      if (receipt.status === 'not_found') {
        this.retire(item);
        return;
      }
      if (receipt.session_id !== sid ||
        receipt.session_created_at_ms !== item.session_created_at_ms || receipt.operation_id !== op) {
        this.forget(sid);
        return;
      }
      if (receipt.revision == null || receipt.revision < item.revision ||
        !receipt.tool_reviews?.some(r => r.turn === item.turn && r.step === item.step &&
          r.seq === item.seq && r.call_id === item.call_id)) throw new Error();
      this.receive(receipt);
      if (!current()) return;
      if (!(await this.jump(item, current))) throw new Error();
      if (current()) {
        const latest = this.entries.get(key(item))!;
        latest.failed = false;
        this.publish(latest);
      }
    } catch (err) {
      if (!current()) return;
      if (status(err) === 409) {
        this.forget(sid);
        await this.scan();
      } else if ([404,410].includes(Number(status(err)))) this.retire(item);
      else if ([401,403].includes(Number(status(err)))) this.forget(sid);
      else {
        const latest = this.entries.get(key(item))!;
        latest.failed = true;
        this.publish(latest);
      }
    }
  }

  private retire(item: PendingToolReview) {
    const id = scope(item);
    this.retired.add(id);
    for (const entry of this.entries.values()) {
      if (scope(entry.item) === id) this.remove(entry);
    }
  }

  /** A page counts scanned receipts, so an empty page can still have a successor. */
  scan = async (retries = 2): Promise<void> => {
    if (this.lifetime.signal.aborted) return;
    if (this.detach) {
      this.sdk.ui.refreshPendingNotices?.();
      this.changed();
      return;
    }
    if (!this.sdk.ui?.publishNotice) return;
    this.request?.abort();
    const request = this.request = new AbortController();
    const before = new Map(this.entries);
    const seen = new Set<string>();
    const scanned = new Map<string, number>();
    const cursors = new Set<string>();
    let cursor: string | undefined;
    try {
      do {
        const path = '/operations/pending?view=tool-reviews' +
          (cursor ? '&cursor=' + encodeURIComponent(cursor) : '');
        const page: PendingToolReviewPage = await this.sdk.routes.fetch<PendingToolReviewPage>(
          path, {signal:request.signal},
        );
        if (request.signal.aborted) return;
        if (!Array.isArray(page.items)) throw new Error();
        for (const item of page.items) {
          const created = useSessionStore.getState().sessionSummaries[item.session_id]?.created_at_ms;
          if (created != null && item.session_created_at_ms !== created) continue;
          if (this.retired.has(scope(item)) || (this.revisions.get(scope(item)) ?? -1) > item.revision) continue;
          this.forgotten.delete(item.session_id);
          seen.add(key(item));
          scanned.set(scope(item), item.revision);
          this.put(item);
        }
        cursor = page.next_cursor;
        if (cursor && cursors.has(cursor)) throw new Error();
        if (cursor) cursors.add(cursor);
      } while (cursor);
      for (const [k, entry] of before) {
        // Newer local receipts always win over a scan already in flight.
        const op = scope(entry.item);
        if (seen.has(k) || this.entries.get(k) !== entry ||
          entry.item.revision < (this.revisions.get(op) ?? -1)) continue;
        this.remove(entry);
        // An empty result has no version. Exclude old replies up to the
        // last observed revision without excluding a later observation.
        if (!scanned.has(op)) scanned.set(op, entry.item.revision + 1);
      }
      for (const [op, revision] of scanned) {
        this.revisions.set(op,Math.max(revision, this.revisions.get(op) ?? 0));
      }
      this.suspended = false;
      this.sdk.ui?.withdrawNotice?.(incomplete);
      this.changed();
    } catch (err) {
      if (request.signal.aborted) return;
      if (status(err) === 409 && retries > 0) return this.scan(retries - 1);
      if (status(err) === 401 || status(err) === 403) this.forget();
      this.sdk.ui?.publishNotice?.({
        id: incomplete,
        title: this.zh ? '待核实操作检查未完成' : 'Pending tool check incomplete',
        detail: this.zh ? '可在原会话查看执行记录' : 'Records are still available in the original chat.',
        action: {label:this.zh ? '重新检查' : 'Check again', run:() => this.scan()},
      });
    }
  };
}
