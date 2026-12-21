import { createContext, useContext, useState, type ReactNode } from 'react';
import type { TimelineToolItem, TimelineTurn } from './timelineExtractors';

export interface ReviewTarget {
  operationId?: string;
  callId: string;
  step?: number;
  seq?: number;
  token: string;
}

interface ReviewContext {
  tools: TimelineToolItem[];
  selected?: TimelineToolItem;
  token?: string;
  reveal: (tool: TimelineToolItem) => void;
}

const ReviewFocus = createContext<ReviewContext | null>(null);
export const useReviewFocus = () => useContext(ReviewFocus);

export function TurnReviewFocus({turn, target, children}: {
  turn: TimelineTurn;
  target?: ReviewTarget;
  children: ReactNode;
}) {
  const [local, setLocal] = useState<{from?: string; target: ReviewTarget}>();
  if (!turn.uncertainTool) return children;
  const tools = turn.items.flatMap(item => item.kind === 'process_group'
    ? item.tools.filter(tool => tool.unknownOutcome) : []);
  const current = local && local.from === target?.token ? local.target : target;
  const matches = current && tools.filter(tool => tool.callId === current.callId &&
    (current.operationId == null || tool.reviewOperationId === current.operationId) &&
    (current.seq == null || tool.resultSeq === current.seq) &&
    (current.step == null || tool.step === current.step));
  const selected = matches?.length === 1 ? matches[0] : undefined;
  const reveal = (tool: TimelineToolItem) => setLocal({from: target?.token, target:{
    callId: tool.callId, step: tool.step, seq: tool.resultSeq, token: crypto.randomUUID(),
  }});
  return <ReviewFocus.Provider value={{tools, selected, token:current?.token, reveal}}>
    {children}
  </ReviewFocus.Provider>;
}
