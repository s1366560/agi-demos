import { useCallback, useEffect, useRef, useState } from 'react';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { RecoveryStore } from '@agistack/plugin-ui-sdk';
import type { botNotices } from './botNotices';

// A valid operation ID alone does not prove an acknowledgement. Older receipts
// can reserve the ID while lacking a recorded task, or describe a message.
export function acknowledgedControl(receipt: OperationReceipt) {
  return receipt.status !== 'not_found' && !!receipt.task_id && !receipt.message_id;
}

export function useControlReceipts(
  store: RecoveryStore, operation: (id: string) => Promise<OperationReceipt>,
  refresh: () => Promise<unknown>, reconnected: number, notices: ReturnType<typeof botNotices>,
) {
  const pending = useRef(new Set<string>());
  const inFlight = useRef(new Set<string>());
  const [checks, setChecks] = useState(0);
  const [count, setCount] = useState(0);
  const [missing, setMissing] = useState(false);
  const checkControls = useCallback(() => setChecks(n => n + 1), []);
  const mark = useCallback((id: string, uncertain: boolean) => {
    if (uncertain) pending.current.add(id);
    else pending.current.delete(id);
    notices.control(id, uncertain);
    setCount(pending.current.size);
  }, [notices]);
  useEffect(() => {
    let active = true;
    void store.load().then(async ({operations}) => {
      let changed = false;
      for (const op of operations) {
        if (!active || op.kind !== 'control' || inFlight.current.has(op.id)) continue;
        try {
          const receipt = await operation(op.id);
          if (!active) return;
          if (receipt.status === 'not_found') setMissing(true);
          else if (acknowledgedControl(receipt)) changed = true;
          else { mark(op.id,true); continue; }
          mark(op.id,false);
          await store.forget(op.id);
        } catch {
          if (active) mark(op.id,true);
        }
      }
      if (active && changed) void refresh();
    });
    return () => { active = false; };
  }, [store, operation, refresh, reconnected, checks, mark]);

  return { mark, inFlight, count, checkControls, missing, setMissing };
}
