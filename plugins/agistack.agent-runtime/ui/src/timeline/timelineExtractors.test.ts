import '@testing-library/jest-dom/vitest';
import { describe, expect, it } from 'vitest';

import {
  extractAssistantText,
  extractTextFromBlocks,
  extractThinkingFromEvent,
} from './timelineExtractors';

describe('timelineExtractors ContentBlock::Thinking support', () => {
  it('extracts unredacted ContentBlock::Thinking blocks and skips redacted ciphertext', () => {
    const payload = {
      data: {
        content: [
          { kind: 'thinking', text: 'First thought', signature: 'sig_1', redacted: false },
          { kind: 'thinking', text: 'OPAQUE_CIPHERTEXT_BLOB', redacted: true },
          { kind: 'thinking', text: 'Second thought', signature: 'sig_2', redacted: false },
          { kind: 'text', text: 'Final visible answer' },
        ],
        stream: [{ kind: 'thinking_delta', text: 'fallback stream' }],
      },
    };

    const thinking = extractThinkingFromEvent(payload);
    expect(thinking).toBe('First thought\n\nSecond thought');
    expect(thinking).not.toContain('OPAQUE_CIPHERTEXT_BLOB');
  });

  it('never leaks redacted-only thinking blocks and still falls back for legacy events', () => {
    const redactedOnly = {
      data: {
        content: [{ kind: 'thinking', text: 'SECRET_CIPHERTEXT', redacted: true }],
      },
    };
    expect(extractThinkingFromEvent(redactedOnly)).toBe('');

    const streamFallback = {
      data: {
        stream: [
          { kind: 'thinking_delta', text: 'part 1 ' },
          { kind: 'thinking_delta', text: 'part 2' },
        ],
      },
    };
    expect(extractThinkingFromEvent(streamFallback)).toBe('part 1 part 2');

    const legacyField = {
      data: {
        thinking: 'legacy thinking prose',
      },
    };
    expect(extractThinkingFromEvent(legacyField)).toBe('legacy thinking prose');
  });

  it('omits thinking blocks from extractTextFromBlocks and extractAssistantText', () => {
    const blocks = [
      { kind: 'thinking', text: 'internal reasoning', redacted: false },
      { kind: 'thinking', text: 'OPAQUE', redacted: true },
      { kind: 'text', text: 'Hello user' },
    ];
    expect(extractTextFromBlocks(blocks)).toBe('Hello user');
    expect(extractAssistantText({ content: blocks }, 'fallback text')).toBe('Hello user');

    // Thinking-only assistant message (e.g. thinking + tool call) must NOT leak fallbackText.
    const thinkingOnly = {
      content: [{ kind: 'thinking', text: 'calling tool', redacted: false }],
    };
    expect(extractAssistantText(thinkingOnly, 'leaked fallback')).toBe('');

    // Absent content array still respects fallbackText.
    expect(extractAssistantText({}, 'legacy fallback')).toBe('legacy fallback');
  });
});
