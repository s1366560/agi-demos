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
  expect(store.read().recent).toHaveLength(2);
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
