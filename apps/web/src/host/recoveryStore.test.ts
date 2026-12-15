import { expect, it } from 'vitest';
import { recoveryStore } from './useRecoveryStore';

it('restores scoped drafts and deduplicates local receipts without overwriting new text', async () => {
  const first = recoveryStore('owner-a', 'agistack.bot', 'room');
  await first.saveDraft('first');
  await first.remember({ kind: 'send', id: '1', text: 'first' }, true);
  expect((await first.load()).draft).toBe('');
  await first.saveDraft('second');
  await first.remember({ kind: 'send', id: '1', text: 'first' }, true);
  const saved = await recoveryStore('owner-a', 'agistack.bot', 'room').load();
  expect(saved.operations).toHaveLength(1);
  expect(saved.draft).toBe('second');
  expect((await recoveryStore('owner-b', 'agistack.bot', 'room').load()).draft).toBe('');
  expect((await recoveryStore('owner-a', 'agistack.agent-runtime', 'room').load()).operations).toEqual([]);
  await first.forget('1');
  expect(await first.load()).toEqual({draft: 'second', operations: []});
});

it('fails closed without a verified principal', async () => {
  const guest = recoveryStore('', 'agistack.bot', 'room');
  await guest.saveDraft('private');
  expect((await guest.load()).draft).toBe('');
});
