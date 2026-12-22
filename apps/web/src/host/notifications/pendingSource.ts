import type { PendingNoticeDto } from '@/generated/PendingNoticeDto';
import type { PendingNoticePageDto } from '@/generated/PendingNoticePageDto';
import type { UiNotificationPolicyDto } from '@/generated/UiNotificationPolicyDto';
import { pluginFetch } from '@/services/httpBase';
import { isNoticeId } from './noticeSchema';

export const maxRecords = 256;
const maxPages = 128;
const fields = new Set(['id','revision','sequence','reason','session_id','view_id','created_at_ms']);
const bounded = (v:unknown) => isNoticeId(v) && v.length <= 512;
const position = (v:number) => Number.isSafeInteger(v) && v >= 0;

// Data returned from a signed package still crosses a trust boundary. No free
// text, actions, HTML, URL, placement, principal or origin is accepted here.
function valid(row: PendingNoticeDto, plugin: string, reasons: readonly string[]) {
  return !!row && Object.keys(row).every(k => fields.has(k)) &&
    bounded(row.id) && row.id.length <= 510 && reasons.includes(row.reason) &&
    position(row.revision) && position(row.sequence) &&
    (row.session_id === undefined || bounded(row.session_id)) &&
    (row.created_at_ms === undefined || (position(row.created_at_ms) && row.created_at_ms <= 8640000000000000)) &&
    (row.view_id === undefined || (bounded(row.view_id) && row.view_id.startsWith(plugin+':')));
}

export function status(err: unknown) {
  return err && typeof err === 'object' && 'status' in err ? err.status : undefined;
}

export async function readPending(
  plugin: string, generation: string, policy: UiNotificationPolicyDto,
  signal: AbortSignal,
) {
  const base = policy.pending_source;
  if (!base || base.length > 256 || !/^(?:\/[A-Za-z0-9_-]+)+$/.test(base)) throw Error();
  // Count all work, including duplicate rows and retries on a stale snapshot.
  let pages = 0;
  let records = 0;
  // Restart a changed snapshot from the first page. Never combine generations.
  for (let attempt=0; ;attempt++) {
    const result = new Map<string,PendingNoticeDto>();
    const seen = new Set<string>();
    let cursor: string | undefined;
    try {
      do {
        signal.throwIfAborted();
        if (pages >= maxPages || records >= maxRecords) return { result, complete: false };
        pages++;
        const path = base + (cursor ? '?cursor='+encodeURIComponent(cursor) : '');
        const page: PendingNoticePageDto = await pluginFetch<PendingNoticePageDto>(plugin,path,{
          method: 'GET', signal, cache:'no-store', redirect:'error',
          headers: {'x-agistack-plugin-generation':generation},
        });
        signal.throwIfAborted();
        if (!Array.isArray(page.items)) throw Error();
        // Check the cursor before the record budget can stop us mid-page.
        // A cyclic page must never replace a previously valid window.
        cursor = page.next_cursor;
        if (cursor !== undefined) {
          if (!bounded(cursor) || seen.has(cursor)) throw Error();
          seen.add(cursor);
        }
        for (const item of page.items) {
          if (records >= maxRecords) return { result, complete: false };
          records++;
          if (!valid(item,plugin,policy.reasons)) throw Error();
          const old = result.get(item.id);
          if (!old || old.revision < item.revision) result.set(item.id,item);
        }
      } while (cursor);
      return { result, complete: true };
    } catch (error) {
      if (signal.aborted || status(error) !== 409 || attempt >= 2) throw error;
    }
  }
}
