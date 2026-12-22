import { chat } from './plugin_frames.mjs';
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { observePage, openChat } from './desktop_dual_electron.mjs';
import { REPO_ROOT } from './env.mjs';

const { chromium } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const leases = '/api/v1/ui/leases';
const isLease = path => path === leases || path.startsWith(leases + '/');

// A Cloud lease belongs to a particular login session. Chrome must receive
// the HttpOnly ticket for each imported revision on acquire and renewal.
async function login(page, origin, email, password) {
  await page.goto(origin);
  assert.equal(new URL(page.url()).origin, origin);
  assert.ok(await page.evaluate(() => navigator.userAgentData?.brands.some(row => row.brand === 'Google Chrome')),
    'Cloud public acceptance requires Google Chrome');
  await page.getByTestId('host-login-email').fill(email);
  await page.getByTestId('host-login-password').fill(password).catch(() => {
    throw Error('Cannot fill Cloud login form');
  });
  const [response] = await Promise.all([
    page.waitForResponse(origin + '/api/v1/auth/login'),
    page.getByTestId('host-login-submit').click(),
  ]);
  assert.equal(response.status(), 200, 'Chrome login');
  const { token } = await response.json();
  assert.ok(token, 'Chrome login session');
  return (method, path, json) => page.evaluate(async ({origin, method, path, json, token}) => {
    if (location.origin !== origin) throw Error('Unexpected Cloud origin');
    const res = await fetch(path, {
      method, mode:'same-origin', credentials:'same-origin', redirect:'error',
      headers:{Authorization:'Bearer ' + token, 'Content-Type':'application/json'},
      body:JSON.stringify(json),
    });
    if (!res.ok) throw Error(method + ' Cloud UI lease HTTP ' + res.status);
    if (res.status !== 204) return res.json();
  }, {origin, method, path, json, token});
}

export async function launchCloud({t, kit, host, mock, gates, adminEmail, adminPassword, adminAuth, api}) {
  assert.equal(host.profile, 'cloud');
  const { PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, CHROME_BIN } = process.env;
  const app = await chromium.launch({
    headless:true, ...(CHROME_BIN ? {executablePath:CHROME_BIN} : {channel:'chrome'}),
    env:{PATH, TMPDIR, LANG, DISPLAY, XAUTHORITY, SystemRoot, HOME:kit.stage},
  });
  try {
    const page = await app.newPage({viewport:{width:1640, height:1024}, locale:'en-US'});
    const {responses, errors, sockets, frames} = observePage(page);
    const lease = await login(page, host.url, adminEmail, adminPassword);
    await chat(page).locator('.composer-textarea').waitFor({timeout:90000});
    t.diagnostic('Chrome ' + app.version() + ' signed in to Cloud');
    await kit.firstInstall(api);
    const alive = () => assert.ok(app.isConnected() && !page.isClosed(), 'same Chrome page');
    const {input, check} = await openChat(page, api, errors, alive);
    const authenticated = {
      profile:host.profile,
      createSession:body => host.createSession(body, adminAuth),
      request:(method, path, opts) => host.request(method, path, {...opts, auth:adminAuth}),
      json:(method, path, opts) => isLease(path) ? lease(method, path, opts?.json)
        : host.json(method, path, {...opts, auth:adminAuth}),
    };
    const post = (path, json) => isLease(path) ? lease('POST', path, json) : api.post(path, json);
    return { ...api, api, post, host:authenticated, app, mock, page, workspaceDir:kit.options.workspaceDir,
      responses, gates, check, frames, sockets, input };
  } catch (error) {
    await app.close();
    throw error;
  }
}
