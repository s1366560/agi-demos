import { expect, it } from 'vitest';
import { definePlugin } from '../src/index';

// These callbacks deliberately use no host operations. The separate Rust
// installation test covers the real request-bound host and live revocation.
const plugin = definePlugin({
  routes: {
    'GET /users/{id}': (req) => ({ status: 200, body: req.params.id }),
    'GET /files/{*name}': (req) => ({ status: 200, body: req.params.name }),
    'GET /files/recent': () => ({ status: 200, body: 'latest' }),
  },
  events: {
    subscribes: { 'task.*': (event) => event.payload },
    handles: { 'task.read': (event, config) => [event.payload, config.version] },
    intercepts: { 'task.create': (event) => ({ payload: { ...event.payload, checked: true } }) },
  },
})();

it('uses the host-selected route parameters and supports wildcard paths', () => {
  const get = (path, params) => plugin.handleRoute({ method: 'GET', path, params }, {});
  expect(get('/files/recent/', {})).toEqual({ status: 200, body: 'latest' });
  expect(get('/users/12', { id: '12' })).toEqual({ status: 200, body: '12' });
  expect(get('/files/docs/foo', { name: 'docs/foo' })).toEqual({ status: 200, body: 'docs/foo' });
  expect(() => get('/users/13', { id: '12' })).toThrow();
});

it('dispatches events, requests and waterfall callbacks to their own maps', () => {
  const event = { topic: 'task.read', payload: { id: 2 } };
  expect(plugin.handleEvent(event, {})).toEqual({ id: 2 });
  expect(plugin.handleEventRequest(event, { version: 1 })).toEqual([{ id: 2 }, 1]);
  expect(plugin.interceptEvent({ ...event, topic: 'task.create' }, {}))
    .toEqual({ payload: { id: 2, checked: true } });
  expect(() => plugin.handleEvent({ ...event, topic: 'task' }, {})).toThrow();
  expect(() => plugin.handleEventRequest({ ...event, topic: 'toString' }, {})).toThrow();
});
