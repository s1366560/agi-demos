import { expect, it, vi } from 'vitest';
import { PanelIssues } from './panels';
import { NotificationStore } from './store';
import { PluginTaskWatch } from './pluginTasks';

const sample = {
  id: 'one',
  plugin_id: 'demo',
  kind: 'install',
  status: 'running',
  created_at_ms: 1,
  spec: '/private/source',
  progress: 0,
  stage: 'checking',
  needs_reload: false,
  needs_restart: false,
  started_at_ms: null,
  finished_at_ms: null,
  lines: ['secret logs'],
  error: 'raw diagnostics',
};
it('tracks new failures across navigation without resurfacing old tasks or submitting requests', async () => {
  const store = new NotificationStore();
  const open = vi.fn();
  const panel = new PanelIssues(store, open).for('plugins:tasks');
  const run = new PluginTaskWatch(panel);
  run.observe([{ ...sample, status: 'failed', id: 'historic' }]);
  expect(store.read().current).toHaveLength(0);
  run.observe([sample, { ...sample, id: 'two' }]);
  run.observe([
    { ...sample, status: 'failed' },
    { ...sample, id: 'two', status: 'failed' },
  ]);
  expect(store.read().current).toHaveLength(2);
  expect(JSON.stringify(store.read())).not.toMatch(/private|diagnostics|secret logs/);
  store.read().current[0].action!.run();
  expect(open).toHaveBeenCalledWith('plugins:tasks');
  panel.resolve('task:one');
  run.observe([
    { ...sample, status: 'failed' },
    { ...sample, id: 'two', status: 'failed' },
  ]);
  expect(store.read().current).toHaveLength(1);
  run.observe([{ ...sample, id: 'three', created_at_ms: 2, status: 'done' }]);
  expect(store.read().current).toHaveLength(0);
  expect(store.read().recent.filter(({ title }) => title.includes('failed'))).toHaveLength(2);
  expect(store.read().recent.filter(({ title }) => title.includes('completed'))).toHaveLength(1);
});

it('does not leak a local installation spec, or poll indefinitely after the task list resets', () => {
  const store = new NotificationStore();
  const panel = new PanelIssues(store, vi.fn()).for('plugins:tasks');
  const run = new PluginTaskWatch(panel);
  run.observe([]);
  run.submitted([{ ...sample, plugin_id: '/home/local/package.agipkg' }]);
  run.observe([{ ...sample, plugin_id: '/home/local/package.agipkg', status: 'failed' }]);
  expect(store.read().current[0].detail).toBeFalsy();
  run.submitted([{ ...sample, id: 'two' }]);
  run.observe([]);
  expect(store.read().current.every((item) => item.id !== 'task:one')).toBe(true);
  expect(store.read().current.some((item) => item.title.includes('Request unconfirmed'))).toBe(true);
  expect(store.read().recent).toHaveLength(0);
});

it('follows the live queue when an overview misses a newly submitted batch', () => {
  const store = new NotificationStore();
  const panel = new PanelIssues(store, vi.fn()).for('plugins:tasks');
  const run = new PluginTaskWatch(panel);
  run.observe([]);
  run.submitted([sample]);
  const lateOverview = run.beginRead();
  const update = run.beginRead('queue');
  run.beginRead()([]);
  expect(store.read().current).toHaveLength(0);
  update([{ ...sample, status: 'failed' }]);
  lateOverview([]);
  expect([...panel.read().keys()]).toEqual(['task:one']);
});

it.each(['done', 'failed'])('keeps a fast %s result when the enqueue reply arrives late', (status) => {
  const panel = new PanelIssues(new NotificationStore(), vi.fn()).for('plugins:tasks');
  const run = new PluginTaskWatch(panel);
  run.observe([]);
  const terminal = { ...sample, status };
  run.observe([terminal]);
  run.submitted([{ ...sample, status: 'pending' }]);
  run.observe([terminal]);
  run.readFailed();
  expect(panel.read().has('task-read')).toBe(false);
  expect(panel.read().has('task:one')).toBe(status === 'failed');
  run.beginRead()([terminal, { ...sample, id: 'two', status: 'failed' }]);
  expect(panel.read().has('task:two')).toBe(true);
});

it('tracks an immediately failed submission even before the first background read', () => {
  const panel = new PanelIssues(new NotificationStore(), vi.fn()).for('plugins:tasks');
  const run = new PluginTaskWatch(panel);
  run.submitted([{ ...sample, status: 'failed' }]);
  run.readFailed();
  expect([...panel.read().keys()]).toEqual(['task:one']);
});

it.each(['done', 'failed'])('identifies our fast %s result in the initial history when the receipt arrives', (status) => {
  const store = new NotificationStore();
  const panel = new PanelIssues(store, vi.fn()).for('plugins:tasks');
  const run = new PluginTaskWatch(panel);
  run.observe([{ ...sample, status }]);
  expect(store.read()).toMatchObject({ current: [], recent: [] });
  run.submitted([sample]);
  run.submitted([sample]);
  run.readFailed();
  expect([...panel.read().keys()]).toEqual(status === 'failed' ? ['task:one'] : []);
  expect(store.read().recent).toHaveLength(status === 'done' ? 1 : 0);
});

it('retires the submission alert, actions and late receipts when access is revoked', () => {
  const store = new NotificationStore();
  const open = vi.fn();
  const panels = new PanelIssues(store, open);
  const run = new PluginTaskWatch(panels.for('plugins:tasks'));
  run.reportSubmissionFailure();
  run.reportSubmissionFailure();
  expect(store.read().current).toHaveLength(1);
  const action = store.read().current[0].action!;
  panels.restrict(() => false);
  action.run();
  run.reportSubmissionFailure();
  run.submitted([{ ...sample, status: 'done' }]);
  expect(open).not.toHaveBeenCalled();
  expect(store.read()).toMatchObject({ current: [], recent: [] });
});

it('records success and cancellation once without turning them into unread errors or resurfacing history', () => {
  const store = new NotificationStore();
  const panel = new PanelIssues(store, vi.fn()).for('plugins:tasks');
  const run = new PluginTaskWatch(panel);
  run.observe([{ ...sample, id: 'history', status: 'done' }]);
  expect(store.read().recent).toHaveLength(0);
  const pending = { ...sample, plugin_id: '/private/build.agipkg' };
  const second = { ...sample, id: 'two' };
  run.submitted([pending, second]);
  const results = [
    { ...pending, status: 'done', needs_reload: true },
    { ...second, status: 'cancelled' },
  ];
  run.observe(results);
  run.observe(results);
  run.submitted([pending, second]);
  expect(store.read().current).toHaveLength(0);
  expect(store.read().recent).toHaveLength(2);
  expect(store.read().recent.map(row => row.title).join(' ')).toMatch(/completed/i);
  expect(store.read().recent.map(row => row.title).join(' ')).toMatch(/cancelled/i);
  expect(JSON.stringify(store.read())).not.toMatch(/private|agipkg|secret logs|raw diagnostics/);
});

const restart = {
  plugin_id: 'demo',
  needs_restart: true,
  needs_reload: true,
  recorded_at_ms: 4,
  reason: '/private/startup-settings',
};

it('keeps one current restart across queue, overview and tab changes until confirmed cleared', () => {
  const store = new NotificationStore();
  const open = vi.fn();
  const panel = new PanelIssues(store, open).for('plugins:tasks');
  const leave = panel.enter();
  const run = new PluginTaskWatch(panel);
  run.submitted([sample]);
  const stale = run.beginRead();
  const done = { ...sample, status: 'done', needs_restart: true };
  run.beginRead('queue')([done]);
  stale([], []);
  expect(store.read().current).toMatchObject([{ viewId: 'host:plugins', inline: true, detail: 'demo' }]);
  leave();
  run.beginRead()([done], [restart]);
  run.beginRead('queue')([done]);
  expect(store.read().current).toMatchObject([{ inline: false, detail: 'demo' }]);
  store.read().current[0].action!.run();
  expect(open).toHaveBeenCalledExactlyOnceWith('plugins:tasks');
  run.beginRead()([done], []);
  run.beginRead('queue')([done]);
  expect(store.read().current).toHaveLength(0);
  expect(JSON.stringify(store.read())).not.toContain('private');
});

it('honors pending restarts beyond the queue history and clears only the uninstalled plugin', () => {
  const store = new NotificationStore();
  const run = new PluginTaskWatch(new PanelIssues(store, vi.fn()).for('plugins:tasks'));
  run.beginRead()([], [
    restart,
    { ...restart, plugin_id: '/private/package.agipkg' },
    { ...restart, plugin_id: 'reload', needs_restart: false },
  ]);
  expect(store.read().current).toHaveLength(2);
  expect(JSON.stringify(store.read())).not.toContain('private');
  run.submitted([{ ...sample, kind: 'uninstall', status: 'done' }]);
  expect(store.read().current).toHaveLength(1);
  expect(store.read().current[0].detail).toBeFalsy();
});

it('does not resurrect a restart for an installation already removed before the first read', () => {
  const store = new NotificationStore();
  const run = new PluginTaskWatch(new PanelIssues(store, vi.fn()).for('plugins:tasks'));
  run.observe([
    { ...sample, id: 'uninstall', status: 'done', kind: 'uninstall', created_at_ms: 3 },
    { ...sample, id: 'install', status: 'done', needs_restart: true },
  ]);
  expect(store.read()).toMatchObject({ current: [], recent: [] });
});

it('drops a restart from a previous host when its entire task queue resets', () => {
  const store = new NotificationStore();
  const run = new PluginTaskWatch(new PanelIssues(store, vi.fn()).for('plugins:tasks'));
  run.submitted([{ ...sample, status: 'done', needs_restart: true }]);
  run.submitted([]);
  expect(store.read().current).toHaveLength(1);
  run.beginRead('queue')([]);
  expect(store.read()).toMatchObject({ current: [], recent: [] });
});
