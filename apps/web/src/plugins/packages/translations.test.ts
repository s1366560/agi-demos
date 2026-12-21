import { expect, it } from 'vitest';
import { packageTranslations, lookupMessage } from './translations';

it('resolves only known historical versions and prefers a signed dictionary', async () => {
  const id = 'agistack.agent-runtime';
  for (const version of [undefined, '0.2.3', '0.2.7', '0.3.0', '0.3.1', '0.2.4-preview.1',
    '0.2.4-local.', '0.2.4-local.1.extra', '0.3.0-local.1']) {
    expect(await packageTranslations(id, version, {})).toBeUndefined();
  }
  const legacy = await packageTranslations(id, '0.2.5', {});
  expect(legacy?.en['timeline.turnCompleted']).toBe('Completed in {duration}');
  expect(await packageTranslations(id, '0.2.6', {})).toBe(legacy);
  const translations = {en:{'timeline.turnCompleted': 'custom {duration}'}};
  expect(await packageTranslations(id, '0.2.5', {agistackUi:{ translations }})).toBe(translations);
  expect(lookupMessage(translations, 'de', 'timeline.turnCompleted', {duration: 5})).toBe('custom 5');
});

it.each([
  ['agent-runtime', '0.2.4', 'composer.placeholder', '输入消息，或按 / 查看命令...'],
  ['dev-workspace', '0.2.3', 'workspace.add', '添加工作区...'],
  ['llm-router', '0.2.4', 'models.selector.localEcho', '本地回显'],
  ['deliverables', '0.2.3', 'rightbar.tab.changes', '变更'],
  ['plan-todo', '0.2.3', 'rightbar.tab.plan', '计划'],
])('restores %s labels for the desktop release and its local builds', async (name, version, key, label) => {
  const id = 'agistack.' + name;
  for (const build of [version, version + '-local.1', version + '-local.20261217.2']) {
    const messages = await packageTranslations(id, build, {});
    expect(lookupMessage(messages, 'zh-CN', key)).toBe(label);
    expect(lookupMessage(messages, 'en', key)).toBeTruthy();
    const translations = { en: { [key]: 'package label' } };
    expect(await packageTranslations(id, build, { agistackUi: { translations } })).toBe(translations);
  }
});

it('interpolates legacy workspace actions for a named folder', async () => {
  const messages = await packageTranslations('agistack.dev-workspace', '0.2.3-local.1', {});
  expect(lookupMessage(messages, 'en', 'workspace.addFolderTo', { name: 'Demo' })).toBe('Add folder to Demo');
});

it('limits package dictionary visibility to the authorized contribution', async () => {
  expect(await packageTranslations('agistack.other', '0.2.4', {})).toBeUndefined();
  for (const id of ['dev-workspace', 'plan-todo', 'llm-router', 'deliverables']) {
    const legacy = await packageTranslations('agistack.' + id, '0.2.4', {});
    expect(Object.keys(legacy!.en)).toEqual(Object.keys(legacy!['zh-CN']));
    expect(await packageTranslations('agistack.' + id, '0.3.0', {})).toBeUndefined();
  }
});

it('does not tell users of legacy agent plugins to authorize a tool in the composer', async () => {
  const messages = await packageTranslations('agistack.agent-runtime', '0.2.6', {});
  for (const locale of ['en','zh-CN']) {
    expect(lookupMessage(messages, locale, 'hitl.fallbackTitle', {calls:'hitl'})).not.toContain('hitl');
    expect(lookupMessage(messages, locale, 'hitl.fallbackHint')).toMatch(/approval card|审批卡/);
  }
});
