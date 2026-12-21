// Cloud only exposes remote MCP transports and cannot grant desktop access.
// Exercise both signed settings panels without enabling local processes.
import assert from 'node:assert/strict';

export const cloudPanels = {
  cua: {
    async probe({host, get, desktop}) {
      const path = '/api/v1/p/agistack.cua/access/';
      const system = await get(path+'system');
      assert.equal(system.helper_available, false);
      assert.equal(system.supports_system_input, false);
      assert.equal((await get(path+'system-input')).writable, false);
      const before = await get(path+'applications');
      assert.equal(before.persistence_available, false);
      assert.deepEqual(before.grants, []);
      const attempt = await host.request('POST', path+'decision', {
        json: {id:'com.demo.blocked', decision:'always_allow'},
      });
      assert.equal(attempt.status, 403);
      assert.deepEqual(await get(path+'applications'), before);
      assert.deepEqual(desktop.pids(), []);
    },
    async verify(root) {
      const panel = root.getByTestId('cua-saved-applications');
      await panel.getByText('Saved permissions are only available in the desktop app.', {exact:true}).waitFor();
      assert.ok(await root.getByTestId('cua-system-input-toggle').isDisabled());
      return panel;
    },
  },
  mcp: {
    async probe({host, get}) {
      const path = '/api/v1/p/agistack.mcp/';
      const capabilities = await get(path+'capabilities');
      assert.ok(capabilities.can_manage);
      assert.deepEqual([...capabilities.transports].sort(), ['http','ws']);
      const attempt = await host.request('POST', path+'servers', {
        json: {name:'blocked', transport:'stdio', command:'no-such-command'},
      });
      assert.equal(attempt.status, 403);
      assert.deepEqual(await get(path+'servers'), []);
    },
    async verify(root, next) {
      const section = root.locator('section.card').filter({hasText:'MCP Servers'});
      const transport = section.getByLabel('MCP transport');
      await transport.waitFor();
      assert.deepEqual(await transport.evaluate(el=>Array.from(el.options,o=>o.value).sort()), ['http','ws']);
      const badge = section.locator('.count-badge');
      assert.equal(await badge.innerText(), next ? '0 servers · 0 tools' : '0');
      return badge;
    },
  },
};
