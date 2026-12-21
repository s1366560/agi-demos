import type { FailureInfo } from '@agistack/plugin-contracts/generated/FailureInfo';
import type { LlmNetworkErrorDto } from '@agistack/plugin-contracts/generated/LlmNetworkErrorDto';
import type { SessionEventPayloadDto } from '@agistack/plugin-contracts/generated/SessionEventPayloadDto';
import type { TokenUsageDto } from '@agistack/plugin-contracts/generated/TokenUsageDto';
import type { ToolCardDto } from '@agistack/plugin-contracts/generated/ToolCardDto';
import type { ToolCardViewDto } from '@agistack/plugin-contracts/generated/ToolCardViewDto';
import type { ToolErrorInfoDto } from '@agistack/plugin-contracts/generated/ToolErrorInfoDto';

/** Mirrors ToolErrorInfo::outcome_unknown, including records predating effect metadata. */
export function isUnknownToolOutcome(error?: ToolErrorInfoDto): boolean {
  return !!error && (error.effect === 'unknown' || error.code === 'TOOL_CALL_INTERRUPTED' ||
    error.code === 'TOOL_OUTCOME_UNKNOWN' || (error.effect == null &&
      ['TOOL_TIMEOUT', 'TOOL_CANCELLED', 'EXECUTION_FAILED'].includes(error.code)));
}

export type ProcessCategory =
  | 'read'
  | 'search'
  | 'edit'
  | 'write'
  | 'commands'
  | 'code'
  | 'web'
  | 'subagents'
  | 'plan'
  | 'memory'
  | 'tools';

export type TimelineToolStatus =
  | 'skipped'
  | 'preparing'
  | 'running'
  | 'awaiting_human'
  | 'succeeded'
  | 'failed'
  | 'stopped';

export type HitlDecisionKind = 'approve_once' | 'approve_session' | 'deny' | 'answer';

export interface TimelineToolItem {
  resultSeq?: number;
  resultTurn?: number;
  unknownOutcome?: boolean;
  replayPrevented?: boolean;
  reviewOperationId?: string;
  callId: string;
  name: string;
  category: ProcessCategory;
  turn: number;
  step: number;
  status: TimelineToolStatus;
  isError: boolean;
  isAborted?: boolean;
  hitlDecision?: HitlDecisionKind;
  hitlReason?: string;
  rawArguments?: string;
  outputPreview?: string;
  card?: ToolCardDto;
  startedAtMs?: number;
  endedAtMs?: number;
  durationMs?: number;
  subCalls: TimelineToolItem[];
}

export interface TimelineReasoningItem {
  id: string;
  text: string;
  streaming: boolean;
  startedAtMs?: number;
  durationMs?: number;
  seq?: number;
}

export interface TimelineContextItem {
  id: string;
  seq: number;
  producer: string;
  form?: string;
  metadata?: Record<string, unknown> | null;
  text: string;
}

export type TimelineProcessEntry =
  | { kind: 'reasoning'; item: TimelineReasoningItem }
  | { kind: 'tool'; item: TimelineToolItem }
  | { kind: 'context'; item: TimelineContextItem };

export interface TimelineProcessGroup {
  id: string;
  kind: 'process_group';
  running: boolean;
  categories: ProcessCategory[];
  reasoning: TimelineReasoningItem[];
  tools: TimelineToolItem[];
  contexts: TimelineContextItem[];
  entries: TimelineProcessEntry[];
}

export interface TimelineUserMessage {
  operationId?: string;
  seq: number;
  text: string;
  images: string[];
  timestampMs: number;
  pending?: boolean;
  pendingId?: string;
  invokedSkills?: string[];
}

export interface TimelineTurnTrigger {
  seq: number;
  kind: 'subagent_settled' | 'agent_message';
  senderSessionId: string;
  summary: string;
  stopReason?: string;
  text: string;
  timestampMs: number;
}

export type TimelineBodyItem =
  | TimelineProcessGroup
  | {
      id: string;
      kind: 'assistant_reply';
      seq: number;
      text: string;
      streaming: boolean;
      hasToolCalls: boolean;
      isFinalAnswer: boolean;
      interrupted: boolean;
      timestampMs?: number;
      usage?: TokenUsageDto;
    }
  | {
      id: string;
      kind: 'steering';
      seq: number;
      text: string;
      images: string[];
      timestampMs: number;
      pending?: boolean;
    }
  | {
      id: string;
      kind: 'hitl_resolution';
      seq: number;
      callId?: string;
      toolName?: string;
      decision: HitlDecisionKind;
      detail?: string;
      timestampMs: number;
      pending?: boolean;
    }
  | {
      id: string;
      kind: 'compaction';
      seq: number;
      shadowedTokens: number;
      summary?: string;
    }
  | {
      id: string;
      kind: 'turn_error';
      networkError?: LlmNetworkErrorDto;
      failure?: FailureInfo;
      partial?: string;
      seq: number;
      message: string;
      reason: 'error' | 'refusal';
    }
  | {
      id: string;
      kind: 'turn_max_tokens';
      seq: number;
      reason: 'max_steps' | 'max_tokens';
    }
  | {
      id: string;
      kind: 'system';
      seq: number;
      text: string;
    };

export interface TimelineModifiedFile {
  path: string;
  addedLines: number;
  removedLines: number;
}

export interface TimelineTurn {
  uncertainTool?: boolean;
  reviewOperationIds?: string[];
  turn: number;
  anchorSeq: number;
  status: 'running' | 'awaiting_human' | 'completed' | 'stopped' | 'failed';
  endReason: string | null;
  hasHumanInterruption: boolean;
  startedAtMs: number;
  endedAtMs: number | null;
  durationMs: number | null;
  userMessages: TimelineUserMessage[];
  trigger?: TimelineTurnTrigger;
  items: TimelineBodyItem[];
  modifiedFiles: TimelineModifiedFile[];
  summaryCategories: ProcessCategory[];
  usage: TokenUsageDto | null;
  previewPrompt: string;
  previewResponse: string;
}

export function classifyToolCategory(toolName: string): ProcessCategory {
  const n = toolName.toLowerCase();
  if (n === 'read' || n === 'read_file' || n === 'read_image' || n === 'list_dir' || n === 'list') {
    return 'read';
  }
  if (n === 'grep' || n === 'glob' || n === 'find' || n === 'search' || n.includes('lsp')) {
    return 'search';
  }
  if (n === 'edit' || n === 'apply_patch' || n === 'patch' || n === 'replace') {
    return 'edit';
  }
  if (n === 'write' || n === 'write_file' || n === 'create_file') {
    return 'write';
  }
  if (n === 'bash' || n === 'shell' || n === 'exec' || n.includes('terminal')) {
    return 'commands';
  }
  if (n === 'run_code' || n.includes('ptc')) {
    return 'code';
  }
  if (n.includes('web') || n.includes('browser') || n.includes('fetch')) {
    return 'web';
  }
  if (n.includes('subagent') || n.includes('team')) {
    return 'subagents';
  }
  if (n.includes('plan') || n.includes('todo')) {
    return 'plan';
  }
  if (n.includes('memory') || n.includes('graph')) {
    return 'memory';
  }
  return 'tools';
}

/**
 * Extract persisted thinking text from `AssistantMessage.stream` (`CompactStreamFrame::ThinkingDelta`)
 * with fallbacks for legacy `data.thinking` and thinking blocks inside `data.content`.
 */
export function extractThinkingFromEvent(
  payload: SessionEventPayloadDto | Record<string, unknown>,
): string {
  const raw = payload as unknown as Record<string, unknown>;
  const data = ((raw.data as Record<string, unknown> | undefined) ?? raw) as Record<
    string,
    unknown
  >;

  if (Array.isArray(data.content)) {
    const parts: string[] = [];
    for (const block of data.content) {
      if (block && typeof block === 'object') {
        const b = block as Record<string, unknown>;
        const tag = b.kind ?? b.type;
        if (
          (tag === 'thinking' || tag === 'reasoning') &&
          b.redacted !== true &&
          typeof b.text === 'string' &&
          b.text.trim()
        ) {
          parts.push(b.text.trim());
        }
      }
    }
    if (parts.length > 0) return parts.join('\n\n');
  }

  if (Array.isArray(data.stream)) {
    const streamChunks: string[] = [];
    for (const frame of data.stream) {
      if (frame && typeof frame === 'object') {
        const f = frame as Record<string, unknown>;
        if (f.kind === 'thinking_delta' && typeof f.text === 'string') {
          streamChunks.push(f.text);
        }
      }
    }
    const joinedStream = streamChunks.join('').trim();
    if (joinedStream) return joinedStream;
  }

  if (typeof data.thinking === 'string' && data.thinking.trim()) {
    return data.thinking.trim();
  }
  if (typeof data.reasoning === 'string' && data.reasoning.trim()) {
    return data.reasoning.trim();
  }

  return '';
}

export function extractTextFromBlocks(content: unknown): string {
  if (!Array.isArray(content)) return '';
  const parts: string[] = [];
  for (const block of content) {
    if (block && typeof block === 'object') {
      const b = block as Record<string, unknown>;
      const kind = b.kind ?? b.type;
      if (kind === 'image_ref' || kind === 'thinking' || kind === 'reasoning') continue;
      if (typeof b.text === 'string' && b.text.trim()) {
        parts.push(b.text);
      } else if (typeof b.preview === 'string' && b.preview.trim()) {
        parts.push(b.preview);
      }
    }
  }
  return parts.join('\n').trim();
}

export function extractUserContent(
  data: Record<string, unknown>,
  fallbackText: string | null,
): { text: string; images: string[] } {
  const images: string[] = [];
  if (Array.isArray(data.content)) {
    const textParts: string[] = [];
    for (const block of data.content) {
      if (!block || typeof block !== 'object') continue;
      const b = block as Record<string, unknown>;
      const kind = b.kind ?? b.type;
      if (kind === 'image_ref' && typeof b.media_id === 'string' && b.media_id.trim()) {
        images.push(b.media_id.trim());
      } else if (typeof b.text === 'string' && b.text.trim()) {
        textParts.push(b.text);
      } else if (typeof b.preview === 'string' && b.preview.trim()) {
        textParts.push(b.preview);
      }
    }
    return { text: textParts.join('\n').trim(), images };
  }
  return { text: (fallbackText ?? '').trim(), images };
}

export function extractAssistantText(
  data: Record<string, unknown>,
  fallbackText: string | null,
): string {
  if (Array.isArray(data.content)) {
    const parts: string[] = [];
    for (const block of data.content) {
      if (!block || typeof block !== 'object') continue;
      const b = block as Record<string, unknown>;
      const kind = b.kind ?? b.type;
      if (kind === 'thinking' || kind === 'reasoning') continue;
      if (typeof b.text === 'string') {
        parts.push(b.text);
      } else if (typeof b.preview === 'string') {
        parts.push(b.preview);
      }
    }
    const joined = parts.join('\n');
    if (joined.trim()) return joined;
    if (data.content.length > 0) return '';
  }
  return fallbackText ?? '';
}

export function parseTokenUsage(raw: unknown): TokenUsageDto | undefined {
  if (!raw || typeof raw !== 'object') return undefined;
  const u = raw as Record<string, unknown>;
  const prompt = typeof u.prompt_tokens === 'number' ? u.prompt_tokens : 0;
  const completion = typeof u.completion_tokens === 'number' ? u.completion_tokens : 0;
  const cached = typeof u.cached_tokens === 'number' ? u.cached_tokens : 0;
  const cacheWrite = typeof u.cache_write_tokens === 'number' ? u.cache_write_tokens : 0;
  if (prompt === 0 && completion === 0 && cached === 0 && cacheWrite === 0) {
    return undefined;
  }
  return {
    prompt_tokens: prompt,
    completion_tokens: completion,
    cached_tokens: cached,
    cache_write_tokens: cacheWrite,
  };
}

export function mergeUsage(
  acc: TokenUsageDto | null,
  next: TokenUsageDto | undefined,
): TokenUsageDto | null {
  if (!next) return acc;
  if (!acc) return { ...next };
  return {
    prompt_tokens: acc.prompt_tokens + next.prompt_tokens,
    completion_tokens: acc.completion_tokens + next.completion_tokens,
    cached_tokens: acc.cached_tokens + next.cached_tokens,
    cache_write_tokens: acc.cache_write_tokens + next.cache_write_tokens,
  };
}

export function summarizeCategories(tools: TimelineToolItem[]): ProcessCategory[] {
  const counts = new Map<ProcessCategory, { count: number; firstIdx: number }>();
  let idx = 0;
  const record = (t: TimelineToolItem): void => {
    const prev = counts.get(t.category);
    if (prev) {
      prev.count += 1;
    } else {
      counts.set(t.category, { count: 1, firstIdx: idx++ });
    }
    for (const sub of t.subCalls) {
      record(sub);
    }
  };
  for (const t of tools) record(t);
  return Array.from(counts.entries())
    .sort((a, b) => b[1].count - a[1].count || a[1].firstIdx - b[1].firstIdx)
    .map(([cat]) => cat)
    .slice(0, 3);
}

export function stripMarkdownPreview(raw: string, maxLen: number): string {
  const plain = raw
    .replace(/```[\s\S]*?```/g, ' [code] ')
    .replace(/`([^`]+)`/g, '$1')
    .replace(/\*\*([^*]+)\*\*/g, '$1')
    .replace(/\*([^*]+)\*/g, '$1')
    .replace(/^#{1,6}\s+/gm, '')
    .replace(/\s+/g, ' ')
    .trim();
  if (plain.length <= maxLen) return plain;
  return `${plain.slice(0, maxLen - 1)}…`;
}

export function extractQueuedInputText(item: unknown): string {
  if (!item || typeof item !== 'object') return '';
  const obj = item as Record<string, unknown>;
  if (Array.isArray(obj.content)) {
    const t = extractTextFromBlocks(obj.content);
    if (t) return t;
  }
  if (typeof obj.text === 'string' && obj.text.trim()) {
    return obj.text.trim();
  }
  return '';
}

export interface ParsedHitlResolution {
  decision: HitlDecisionKind;
  callId?: string;
  toolName?: string;
  detail?: string;
}

export function normalizeHitlDecision(raw: string): HitlDecisionKind | null {
  const norm = raw.trim().toLowerCase();
  if (norm === 'approve_once') return 'approve_once';
  if (norm === 'approve_session') return 'approve_session';
  if (norm === 'deny') return 'deny';
  if (norm === 'answer') return 'answer';
  return null;
}

function extractAnswerDetail(text: string): string | undefined {
  const m = text.match(/^\[Human Answer to '[\s\S]*?'\]\s*([\s\S]*)$/);
  if (m) return m[1].trim() || undefined;
  return text.trim() || undefined;
}

function extractDenyDetail(text: string): string | undefined {
  const m = text.match(/\):\s*([\s\S]*?)(?:\.\s*Do not execute it;.*)?$/);
  const cleaned = m?.[1]?.trim();
  if (!cleaned || cleaned === 'Denied in workbench' || cleaned === 'denied by user') {
    return undefined;
  }
  return cleaned;
}

/**
 * Recognizes both structured `MessageSource::Injected { producer: "hitl_resolution|..." }`
 * events and legacy persisted `[HITL Approved Once]` / `[Human Answer to '...']` messages
 * so HITL click resolutions never render as raw system-prompt user bubbles.
 */
export function parseHitlResolution(
  source: Record<string, unknown> | undefined,
  text: string,
): ParsedHitlResolution | null {
  const trimmed = text.trim();
  const producer = typeof source?.producer === 'string' ? source.producer : '';

  if (source?.kind === 'injected' && producer.startsWith('hitl_resolution|')) {
    const parts = producer.split('|');
    const decision = normalizeHitlDecision(parts[1] ?? '');
    if (decision) {
      const callId = parts[2]?.trim() || undefined;
      const toolName = parts.slice(3).join('|').trim() || undefined;
      const detail =
        decision === 'answer'
          ? extractAnswerDetail(trimmed)
          : decision === 'deny'
            ? extractDenyDetail(trimmed)
            : undefined;
      return { decision, callId, toolName, detail };
    }
  }

  if (trimmed.startsWith('[HITL Approved Once]')) {
    const m = trimmed.match(/User approved tool '([^']+)' \(call_id=([^)]+)\)/);
    return {
      decision: 'approve_once',
      toolName: m?.[1],
      callId: m?.[2],
    };
  }

  if (trimmed.startsWith('[HITL Approved Session]')) {
    const m = trimmed.match(/User approved tool '([^']+)' \(call_id=([^)]+)\)/);
    return {
      decision: 'approve_session',
      toolName: m?.[1],
      callId: m?.[2],
    };
  }

  if (trimmed.startsWith('[HITL Denied]')) {
    const m = trimmed.match(/User denied tool '([^']+)' \(call_id=([^)]+)\)/);
    return {
      decision: 'deny',
      toolName: m?.[1],
      callId: m?.[2],
      detail: extractDenyDetail(trimmed),
    };
  }

  if (trimmed.startsWith("[Human Answer to '")) {
    return {
      decision: 'answer',
      toolName: 'ask_user',
      detail: extractAnswerDetail(trimmed),
    };
  }

  return null;
}

export function extractToolErrorInfo(data: Record<string, unknown>): {
  code?: string;
  reason?: string;
} {
  const err = data.error;
  if (!err || typeof err !== 'object') return {};
  const obj = err as Record<string, unknown>;
  return {
    code: typeof obj.code === 'string' ? obj.code : undefined,
    reason: typeof obj.reason === 'string' ? obj.reason : undefined,
  };
}

export function extractToolCardViewFromMeta(meta: unknown): ToolCardViewDto | undefined {
  if (!meta || typeof meta !== 'object') return undefined;
  const obj = meta as Record<string, unknown>;
  if (typeof obj.card !== 'string' || typeof obj.title !== 'string') return undefined;
  if (
    obj.card === 'generic' ||
    obj.card === 'diff' ||
    obj.card === 'terminal' ||
    obj.card === 'search' ||
    obj.card === 'mcp_app'
  ) {
    return obj as unknown as ToolCardViewDto;
  }
  return undefined;
}

