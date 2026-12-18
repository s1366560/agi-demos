import { expect, it } from 'vitest';
import { packageTranslations, lookupMessage } from './translations';

it('resolves only known historical versions and prefers a signed dictionary', async () => {
  const id = 'agistack.agent-runtime';
  for (const version of [undefined, '0.2.4', '0.2.7', '0.3.0', '0.3.1']) {
    expect(await packageTranslations(id, version, {})).toBeUndefined();
  }
  const legacy = await packageTranslations(id, '0.2.5', {});
  expect(legacy?.en['timeline.turnCompleted']).toBe('Completed in {duration}');
  expect(await packageTranslations(id, '0.2.6', {})).toBe(legacy);
  const translations = {en:{'timeline.turnCompleted': 'custom {duration}'}};
  expect(await packageTranslations(id, '0.2.5', {agistackUi:{ translations }})).toBe(translations);
  expect(lookupMessage(translations, 'de', 'timeline.turnCompleted', {duration: 5})).toBe('custom 5');
});

it('limits package dictionary visibility to the authorized contribution', async () => {
  expect(await packageTranslations('agistack.other', '0.2.4', {})).toBeUndefined();
  for (const id of ['dev-workspace', 'plan-todo', 'llm-router', 'deliverables']) {
    const legacy = await packageTranslations('agistack.' + id, '0.2.4', {});
    expect(Object.keys(legacy!.en)).toEqual(Object.keys(legacy!['zh-CN']));
    expect(await packageTranslations('agistack.' + id, '0.3.0', {})).toBeUndefined();
  }
});
