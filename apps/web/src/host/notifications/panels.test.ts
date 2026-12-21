import { expect, it, vi } from 'vitest';
import { isLocal, NotificationStore } from './store';
import { PanelIssues } from './panels';

it('follows a settings check across navigation without keeping a draft or replaying a write', () => {
  const store = new NotificationStore();
  const open = vi.fn();
  const panels = new PanelIssues(store, open);
  const panel = panels.for('settings:network');
  const leave = panel.enter();
  panel.report('read', 'notice.networkRead');
  panel.report('read', 'notice.networkRead');
  panel.report('write', 'notice.checkChange');
  expect(store.read().current).toHaveLength(2);
  expect(isLocal(store.read().current[0], 'settings', null)).toBe(true);
  leave();
  const old = store.read().current[0].action!;
  old.run();
  expect(open).toHaveBeenCalledWith('settings:network');
  panel.resolve('read');
  expect(store.read().current).toHaveLength(1);
  expect(store.read().recent).toHaveLength(1);
  panels.restrict(() => false);
  old.run();
  panel.report('write', 'notice.checkChange');
  expect(open).toHaveBeenCalledOnce();
  expect(store.read().current).toHaveLength(0);
  expect(store.read().recent).toHaveLength(0);
});

it('keeps two plugin tabs independent even if the hidden one completes later', () => {
  const store = new NotificationStore();
  const issues = new PanelIssues(store, vi.fn());
  const market = issues.for('plugins:market');
  const tasks = issues.for('plugins:tasks');
  const leave = market.enter();
  market.report('read', 'notice.marketRead');
  leave();
  tasks.enter();
  tasks.report('read', 'notice.pluginsRead');
  expect(store.read().current.filter((i) => !isLocal(i, 'host:plugins', null))).toHaveLength(1);
  market.resolve('read');
  expect(store.read().current[0]?.inline).toBe(true);
  expect(store.read().current).toHaveLength(1);
});
