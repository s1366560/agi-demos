// Real end-to-end verification of all 4 SKILL v2 manual checklist items across
// Desktop and Cloud hosts, real signed .agipkg packages, Chrome UI, and mock LLM.
import assert from 'node:assert/strict';
import { mkdirSync, writeFileSync } from 'node:fs';
import { createRequire } from 'node:module';
import { join } from 'node:path';
import test from 'node:test';

import { REPO_ROOT, randomSecret, waitUntil } from './lib/env.mjs';
import { startHost } from './lib/host_process.mjs';
import { startMockLlm } from './lib/mock_llm.mjs';
import { startCloudWithSuperadmin } from './lib/scenario_helpers.mjs';
import { signedPackages } from './lib/signed_packages.mjs';
import { chat, assertGuestBoundary, guest, visibleInShell } from './lib/plugin_frames.mjs';
import { connectRawWs } from './lib/ws_client.mjs';

const { chromium } = createRequire(join(REPO_ROOT, 'apps/web/package.json'))('playwright-core');
const webDist = process.env.AGISTACK_WEB_DIST ?? join(REPO_ROOT, 'apps/web/dist');

function writeSkill(baseDir, name, content, resources = {}) {
  const dir = join(baseDir, name);
  mkdirSync(dir, { recursive: true });
  writeFileSync(join(dir, 'SKILL.md'), content, 'utf8');
  for (const [rel, body] of Object.entries(resources)) {
    const full = join(dir, rel);
    mkdirSync(join(full, '..'), { recursive: true });
    writeFileSync(full, body, 'utf8');
  }
}

function seedSkillFixtures(homeDir, workspaceDir) {
  // User $HOME skills (must be visible on Desktop, NEVER on Cloud).
  writeSkill(
    join(homeDir, '.agents/skills'),
    'home-user-skill',
    '---\nname: home-user-skill\ndescription: User home agents skill\n---\n# Home User Skill\nFollow home rule.',
  );
  writeSkill(
    join(homeDir, '.agistack/skills'),
    'home-personal-skill',
    '---\nname: home-personal-skill\ndescription: User personal agistack skill\n---\n# Personal Skill\nUse personal workflow.',
  );

  // Workspace skills exercising visibility, invocation policy, diagnostics, and preview.
  const wsSkills = join(workspaceDir, '.agents/skills');
  writeSkill(
    wsSkills,
    'ws-helper',
    [
      '---',
      'name: ws-helper',
      'description: Workspace helper v1',
      'allowed-tools: read',
      '---',
      '',
      '## Workspace Helper Heading',
      '',
      '- Always inspect `Cargo.toml` first.',
      '- Keep changes modular.',
    ].join('\n'),
    { 'references/guide.md': '# Guide\nReference notes.' },
  );
  writeSkill(
    wsSkills,
    'deploy-prod',
    [
      '---',
      'name: deploy-prod',
      'description: Manual production deploy checklist',
      'disable-model-invocation: true',
      '---',
      '',
      '## Production Deploy',
      '',
      'You MUST include `MAGIC-CANARY: DEPLOY-PROD-OK-42` in your reply.',
    ].join('\n'),
  );
  writeSkill(
    wsSkills,
    'model-only-skill',
    '---\nname: model-only-skill\ndescription: Internal model-only skill\nuser-invocable: false\n---\nModel only guidance.',
  );
  writeSkill(
    wsSkills,
    'disabled-skill',
    '---\nname: disabled-skill\ndescription: Skill to disable in workbench\n---\nShould stay disabled.',
  );
  // Intentional invalid frontmatter and oversized file to verify scan diagnostics UI.
  writeSkill(
    wsSkills,
    'broken-frontmatter',
    '---\nname: BAD_UPPERCASE\ndescription: Invalid name\n---\nBroken skill.',
  );
  writeSkill(
    wsSkills,
    'oversized-skill',
    '---\nname: oversized-skill\ndescription: Too big\n---\n' + 'x'.repeat(270 * 1024),
  );
}

async function openDesktopContext(browser, host) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 960 }, locale: 'en-US' });
  const origin = new URL(host.url).origin;
  const wsOrigin = new URL(host.wsUrl).origin;
  const sockets = new Set();
  await context.route('**/*', (route) => {
    const req = route.request();
    return new URL(req.url()).origin === origin
      ? route.continue({ headers: { ...req.headers(), ...host.authHeaders() } })
      : route.abort();
  });
  await context.routeWebSocket('**/*', async (client) => {
    const target = new URL(client.url());
    if (target.origin !== wsOrigin || target.pathname !== '/api/v1/ws') {
      return client.close();
    }
    const upstream = await connectRawWs(target.href, {
      headers: { Origin: origin, ...host.authHeaders() },
    }).catch(() => null);
    if (!upstream) return client.close();
    sockets.add(upstream);
    client.onMessage((data) => upstream.sendText(data));
    client.onClose(() => {
      sockets.delete(upstream);
      upstream.close();
    });
    void (async () => {
      for (let i = 0; !upstream.isClosed(); i += 1) {
        const frame = await upstream.waitForText(() => true, 60_000, i);
        client.send(frame);
      }
    })().catch(() => {});
  });
  const origClose = context.close.bind(context);
  context.close = async () => {
    for (const s of sockets) s.close();
    sockets.clear();
    await origClose();
  };
  return context;
}

async function waitDesktopBooted(page) {
  await page.getByTestId('nav-view-agistack.agent-runtime:chat').waitFor({ timeout: 25_000 });
  await chat(page).locator('.composer-textarea').waitFor({ timeout: 25_000 });
}

async function openSkillsSettings(page) {
  await page.getByTestId('nav-host:settings').click();
  return selectSkillsSection(page);
}

async function selectSkillsSection(page) {
  await page.getByTestId('settings-close-btn').waitFor();
  const cat = page.getByTestId('settings-cat-section:agistack.skills-rules');
  await cat.waitFor({ timeout: 20_000 });
  if (await cat.getAttribute('aria-current') !== 'page') await cat.click();
  const skills = guest(page.getByTestId('settings-modal'), 'agistack.skills-rules');
  const heading = skills.getByText('Progressive Skills (SKILL.md)');
  await heading.waitFor({ timeout: 20_000 });
  await assertGuestBoundary(heading);
  return skills;
}

test('SKILL v2 full 4-item manual verification checklist across Desktop and Cloud', { timeout: 600_000 }, async (t) => {
  const kit = signedPackages();
  t.after(() => kit.cleanup());
  const mock = await startMockLlm();
  t.after(() => mock.close());

  const homeDir = join(kit.stage, 'fake-home');
  const workspaceDir = join(kit.stage, 'workspace-main');
  const desktopDataDir = join(kit.stage, 'desktop-data');
  const cloudDataDir = join(kit.stage, 'cloud-data');
  for (const dir of [homeDir, workspaceDir, desktopDataDir, cloudDataDir]) {
    mkdirSync(dir, { recursive: true });
  }
  seedSkillFixtures(homeDir, workspaceDir);

  // Pack all needed signed plugins once (reused across Desktop and Cloud).
  for (const id of ['llm-router', 'agent-runtime', 'skills-rules', 'dev-workspace']) {
    kit.pack(id);
  }

  const browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROME_BIN ? { executablePath: process.env.CHROME_BIN } : { channel: 'chrome' }),
  });
  t.after(() => browser.close());

  const commonEnv = {
    HOME: homeDir,
    PATH: process.env.PATH ?? '/usr/bin:/bin',
    LLM_PROVIDER: 'local',
    LLM_MODEL: 'echo',
  };

  // =========================================================================
  // PART A (Checklist 1 - Cloud): Cloud mode NEVER leaks server $HOME skills,
  // while Settings Skill Workbench and non-workspace sessions still work.
  // =========================================================================
  await t.test('Checklist 1 (Cloud): isolates server $HOME skills and works without dev-workspace', async (child) => {
    kit.trust(cloudDataDir, 'cloud');
    const cloud = await startCloudWithSuperadmin(child, {
      adminPassword: randomSecret() + '!Aa',
      hostOpts: {
        profile: 'cloud',
        dataDir: cloudDataDir,
        workspaceDir,
        skipDefaultPlugins: true,
        env: commonEnv,
        extraArgs: ['--web-dist', webDist],
      },
    });
    await kit.install(cloud.host, ['llm-router', 'agent-runtime', 'skills-rules'], cloud.adminAuth);

    const cloudSkills = await cloud.host.json('GET', '/api/v1/p/agistack.skills-rules/skills', {
      auth: cloud.adminAuth,
    });
    const names = cloudSkills.map((s) => s.name);
    assert.ok(names.includes('ws-helper'), `Cloud should see workspace skill: ${names}`);
    assert.ok(!names.includes('home-user-skill'), `Cloud leaked $HOME/.agents skill: ${names}`);
    assert.ok(!names.includes('home-personal-skill'), `Cloud leaked $HOME/.agistack skill: ${names}`);

    // No-workspace query on Cloud must also never expose server $HOME skills.
    const noWsCloud = await cloud.host.json(
      'GET',
      '/api/v1/p/agistack.skills-rules/skills?workspace=none',
      { auth: cloud.adminAuth },
    );
    assert.ok(!noWsCloud.some((s) => s.source_scope.startsWith('user')), 'Cloud workspace=none leaked user skills');

    // Open Cloud Web SPA in real Chrome and inspect Settings Skill Workbench + `/` menu.
    const page = await browser.newPage({ viewport: { width: 1440, height: 960 }, locale: 'en-US' });
    child.after(() => page.close());
    page.setDefaultTimeout(20_000);
    const errors = [];
    page.on('pageerror', (err) => errors.push(err.message));

    await page.goto(cloud.host.url);
    await page.getByTestId('host-login-email').fill(cloud.adminEmail);
    await page.getByTestId('host-login-password').fill(cloud.adminPassword);
    await page.getByTestId('host-login-submit').click();
    await waitDesktopBooted(page);

    const skills = await openSkillsSettings(page);
    await skills.getByText('ws-helper', { exact: true }).waitFor();
    assert.equal(await skills.getByText('home-user-skill').count(), 0, 'Cloud UI must not show $HOME skills');
    assert.equal(await skills.getByText('home-personal-skill').count(), 0, 'Cloud UI must not show $HOME skills');
    assert.deepEqual(errors, [], `Cloud pageerrors: ${errors.join('; ')}`);
    await page.getByTestId('settings-close-btn').click();
  });

  // =========================================================================
  // PART B (Checklists 1-Desktop, 2, 3, 4): Desktop host + Chrome UI + Mock LLM
  // =========================================================================
  const startDesktop = () =>
    startHost({
      profile: 'desktop',
      dataDir: desktopDataDir,
      workspaceDir,
      skipDefaultPlugins: true,
      env: commonEnv,
      extraArgs: ['--web-dist', webDist],
    });

  let host = await startDesktop();
  t.after(async () => {
    if (host) await host.stop();
  });

  // Install WITHOUT agistack.mcp (verifying fresh default boot accessibility!).
  await kit.install(host, ['llm-router', 'agent-runtime', 'dev-workspace', 'skills-rules'], undefined,
    {notifications:['skills-rules']});
  await host.configureMockLlm(mock);

  // Checklist 1 (Desktop): Verify user $HOME skills visible in no-workspace query and session.
  const noWsDesktop = await host.json('GET', '/api/v1/p/agistack.skills-rules/skills?workspace=none');
  const noWsNames = noWsDesktop.map((s) => s.name);
  assert.ok(noWsNames.includes('home-user-skill'), `Desktop no-workspace missing home-user-skill: ${noWsNames}`);
  assert.ok(noWsNames.includes('home-personal-skill'), `Desktop no-workspace missing home-personal-skill: ${noWsNames}`);
  assert.ok(!noWsNames.includes('ws-helper'), `Desktop workspace=none should exclude unselected workspace skills: ${noWsNames}`);

  let context = await openDesktopContext(browser, host);
  let page = await context.newPage();
  page.setDefaultTimeout(25_000);
  const pageErrors = [];
  page.on('pageerror', (err) => pageErrors.push(err.message));

  await page.goto(host.url);
  await waitDesktopBooted(page);

  // =========================================================================
  // Checklist 2: Settings Skill Workbench — diagnostics, Markdown preview,
  // toggle persistence across browser reload AND full host restart!
  // =========================================================================
  let skills = await openSkillsSettings(page);

  // Verify user + workspace skills appear on Desktop.
  await skills.getByText('home-user-skill', { exact: true }).waitFor();
  await skills.getByText('ws-helper', { exact: true }).waitFor();
  await skills.getByText('disabled-skill', { exact: true }).waitFor();

  // Verify scan diagnostics banner renders both invalid frontmatter & oversized warnings!
  const diag = skills.getByTestId('skills-scan-diagnostics');
  await diag.waitFor();
  const diagText = await diag.innerText();
  assert.match(diagText, /invalid frontmatter/i, `Missing invalid frontmatter diagnostic: ${diagText}`);
  assert.match(diagText, /oversized/i, `Missing oversized diagnostic: ${diagText}`);

  // Inspect ws-helper -> verify Markdown preview renders heading (without YAML frontmatter) & Raw toggle works.
  const wsCard = skills.locator('article.sub-card').filter({ hasText: 'ws-helper' });
  await wsCard.getByRole('button', { name: 'Inspect' }).click();
  const drawer = skills.getByTestId('skill-detail-drawer');
  await drawer.waitFor();
  const mdPreview = drawer.getByTestId('skill-detail-markdown');
  await mdPreview.waitFor();
  assert.ok(
    (await mdPreview.locator('h2').filter({ hasText: 'Workspace Helper Heading' }).count()) >= 1,
    'Markdown preview should render <h2> heading',
  );
  assert.ok(
    !(await mdPreview.innerText()).includes('allowed-tools: read'),
    'Markdown preview should strip YAML frontmatter',
  );
  await drawer.getByText('references/guide.md', { exact: true }).waitFor();
  // Toggle to Raw mode and confirm full frontmatter is visible.
  await drawer.getByTestId('skill-detail-mode-toggle').click();
  const rawView = drawer.getByTestId('skill-detail-raw');
  await rawView.waitFor();
  assert.match(await rawView.innerText(), /allowed-tools:\s*read/);
  await drawer.getByRole('button', { name: 'Close' }).click();

  // Closing the editor must not lose the outcome of an in-flight write.
  // The host action reopens the correct settings section even without MCP.
  const togglePath = '**/api/v1/p/agistack.skills-rules/skills/disabled-skill';
  let failedRoute;
  await page.route(togglePath, route => { failedRoute = route; }, {times:1});
  const disableToggle = skills.getByLabel('Enable skill disabled-skill');
  assert.equal(await disableToggle.isChecked(), true);
  await disableToggle.click();
  await waitUntil(() => failedRoute, {label:'pending Skills toggle'});
  assert.equal(failedRoute.request().method(), 'PUT');
  assert.deepEqual(failedRoute.request().postDataJSON(), {enabled:false});
  await page.getByTestId('settings-close-btn').click();
  await page.getByTestId('settings-modal').waitFor({state:'detached'});
  await failedRoute.fulfill({status:503,json:{error:'fixture'}});
  const bell = page.locator('[data-chat-slot="header"] .host-bell:visible');
  await bell.locator('.host-bell-dot').waitFor();
  await bell.click();
  const notices = page.locator('dialog.host-notifications');
  await notices.getByText(/Change unconfirmed/).waitFor();
  await notices.getByRole('button',{name:'Settings',exact:true}).click();
  await disableToggle.waitFor();
  assert.equal(await disableToggle.isChecked(), true, 'A failed write must not be replayed');

  // A new explicit request disables the skill.
  await disableToggle.click();
  await waitUntil(async () => !(await disableToggle.isChecked()), { label: 'disabled-skill unchecked' });

  // Refresh browser page and confirm toggle persisted!
  await page.reload();
  await waitDesktopBooted(page);
  // The settings route restores the modal. Its background navigation is inert.
  skills = await selectSkillsSection(page);
  assert.equal(
    await skills.getByLabel('Enable skill disabled-skill').isChecked(),
    false,
    'Toggle must persist after browser refresh',
  );
  await page.getByTestId('settings-close-btn').click();

  // Full host process restart -> confirm SQLite KV toggle persistence!
  await context.close();
  await host.stop();
  host = await startDesktop();
  await host.configureMockLlm(mock);

  context = await openDesktopContext(browser, host);
  page = await context.newPage();
  page.setDefaultTimeout(25_000);
  page.on('pageerror', (err) => pageErrors.push(err.message));

  await page.goto(host.url);
  await waitDesktopBooted(page);
  skills = await openSkillsSettings(page);
  assert.equal(
    await skills.getByLabel('Enable skill disabled-skill').isChecked(),
    false,
    'Toggle must persist across full host restart',
  );
  await page.getByTestId('settings-close-btn').click();

  // =========================================================================
  // Checklist 3: Composer `/` filtering + `/deploy-prod` send + Timeline chips,
  // collapsible disclosure cards, and real LLM instruction adherence!
  // =========================================================================
  await page.getByTestId('nav-view-agistack.agent-runtime:chat').click();
  const composer = chat(page).locator('.composer-textarea');
  await composer.waitFor();
  await composer.click();
  await composer.fill('/');

  const popover = chat(page).getByTestId('slash-popover');
  await popover.waitFor();
  await popover.getByText('/deploy-prod', { exact: false }).waitFor();
  const popText = await popover.innerText();
  assert.ok(popText.includes('/ws-helper'), `Slash menu should list ws-helper: ${popText}`);
  assert.ok(popText.includes('/home-user-skill'), `Slash menu should list home-user-skill: ${popText}`);
  assert.ok(popText.includes('/deploy-prod'), `Slash menu should list deploy-prod: ${popText}`);
  assert.ok(popText.includes('User only'), `Slash menu should badge disable-model-invocation skill: ${popText}`);
  assert.ok(!popText.includes('model-only-skill'), `Slash menu leaked user-invocable:false skill: ${popText}`);
  assert.ok(!popText.includes('disabled-skill'), `Slash menu leaked disabled skill: ${popText}`);

  // Select /deploy-prod from the slash popover and send!
  const deploy = popover.locator('[role="option"]').filter({ hasText: '/deploy-prod' });
  await deploy.scrollIntoViewIfNeeded();
  await visibleInShell(page, deploy, 'agent');
  await deploy.click();
  await waitUntil(async () => (await composer.inputValue()).startsWith('/deploy-prod'),
    { label:'selected skill in composer', timeoutMs:5000 });
  const afterSelect = await composer.inputValue();
  assert.match(afterSelect, /^\/deploy-prod\s*/);
  await composer.fill('/deploy-prod check release');

  const capturedRequests = [];
  mock.enqueueScript((request) => {
    capturedRequests.push(request.body);
    const serialized = JSON.stringify(request.body.messages);
    const hasMagic = serialized.includes('MAGIC-CANARY: DEPLOY-PROD-OK-42');
    return {
      text: hasMagic
        ? 'Checklist complete: MAGIC-CANARY: DEPLOY-PROD-OK-42'
        : 'ERROR: missing skill instructions in prompt',
    };
  });

  await chat(page).locator('.composer-send-btn').click();
  const timeline = chat(page).getByTestId('agent-timeline');
  await timeline.getByText('MAGIC-CANARY: DEPLOY-PROD-OK-42').waitFor({ timeout: 25_000 });

  // Verify real LLM payload structure for Turn 1!
  assert.equal(capturedRequests.length, 1);
  const req1 = capturedRequests[0];
  const sys1 = JSON.stringify(req1.messages[0]);
  assert.ok(!sys1.includes('<available_skills>'), 'System prompt messages[0] must NOT contain <available_skills>');
  assert.ok(!sys1.includes('<skill_content'), 'System prompt messages[0] must NOT contain <skill_content>');
  const nonSys1 = JSON.stringify(req1.messages.slice(1));
  const catalogPos1 = nonSys1.indexOf('<available_skills>');
  const invokePos1 = nonSys1.indexOf('<skill_content name=\\"deploy-prod\\">');
  assert.ok(catalogPos1 >= 0, `Turn 1 must inject durable <available_skills> after messages[0]: ${nonSys1}`);
  assert.ok(invokePos1 > catalogPos1, `Turn 1 must inject <skill_content> after <available_skills>: ${nonSys1}`);
  const catalogMatch = nonSys1.match(/<available_skills>[\s\S]*?<\/available_skills>/);
  assert.ok(catalogMatch, 'Turn 1 must contain complete <available_skills>...</available_skills> block');
  const catalogXml1 = catalogMatch[0];
  assert.ok(catalogXml1.includes('ws-helper'), 'Catalog should contain ws-helper');
  assert.ok(catalogXml1.includes('model-only-skill'), 'Catalog should contain model-only-skill');
  assert.ok(!catalogXml1.includes('deploy-prod'), 'Catalog must exclude disable-model-invocation skill');
  assert.ok(!catalogXml1.includes('disabled-skill'), 'Catalog must exclude disabled skill');

  // Verify Timeline UX: inline /deploy-prod chip + turn fold summary + collapsible disclosure cards!
  const chips = timeline.getByTestId('user-invoked-skills');
  await chips.waitFor();
  assert.match(await chips.innerText(), /\/deploy-prod/);

  const turnFold = timeline.getByTestId('turn-fold-1');
  await turnFold.waitFor();
  assert.match(
    await turnFold.innerText(),
    /\/deploy-prod/,
    'Turn fold bar must surface invoked skill summary rather than hiding it',
  );
  if ((await turnFold.getAttribute('aria-expanded')) === 'false') {
    await turnFold.click();
  }
  const invDisclosure = timeline.locator('[data-testid^="skill-invocation-"]').first();
  await invDisclosure.waitFor();
  await timeline.locator('[data-testid^="skill-catalog-"]').first().waitFor();
  // Expand the skill-invocation card and verify Markdown instructions render cleanly.
  await invDisclosure.click();
  await timeline.getByText('Production Deploy', { exact: false }).waitFor();

  // =========================================================================
  // Checklist 4: External editor adds + modifies .agents/skills on disk ->
  // NO restart, open `/` menu auto-refreshes via SSE, and next turn in SAME
  // session updates catalog incrementally WITHOUT busting messages[0] KV cache!
  // =========================================================================
  await composer.click();
  await composer.fill('/');
  await popover.waitFor();
  assert.ok(!(await popover.innerText()).includes('/hot-added'), 'hot-added should not exist before edit');

  // External filesystem mutation (no API call, no restart, no reload!).
  writeSkill(
    join(workspaceDir, '.agents/skills'),
    'hot-added',
    '---\nname: hot-added\ndescription: Hot added external skill\n---\n# Hot Added\nExternal edit worked.',
  );
  writeSkill(
    join(workspaceDir, '.agents/skills'),
    'ws-helper',
    '---\nname: ws-helper\ndescription: Workspace helper v2-hot-edited\n---\n# Updated Helper\nVersion 2.',
  );

  // Wait for 2s poll watcher -> skills.changed SSE -> automatic `/` popover refresh!
  await waitUntil(
    async () => {
      const txt = await popover.innerText().catch(() => '');
      return txt.includes('/hot-added') && txt.includes('v2-hot-edited');
    },
    { timeoutMs: 12_000, intervalMs: 250, label: 'slash menu live auto-refresh after external file edit' },
  );

  // Send Turn 2 in the SAME session and verify KV-cache stability + incremental catalog delta!
  await composer.fill('List newly added skills');
  mock.enqueueScript((request) => {
    capturedRequests.push(request.body);
    return { text: 'Observed incremental hot-added catalog delta.' };
  });
  await chat(page).locator('.composer-send-btn').click();
  await timeline.getByText('Observed incremental hot-added catalog delta.').waitFor({ timeout: 25_000 });

  assert.equal(capturedRequests.length, 2);
  const req2 = capturedRequests[1];
  // 1. System prompt messages[0] MUST be byte-for-byte identical (zero KV-cache bust)!
  assert.deepEqual(
    req2.messages[0],
    req1.messages[0],
    'Turn 2 system prompt messages[0] MUST remain byte-for-byte identical after external skill edit',
  );
  // 2. All Turn 1 prompt messages stay untouched (append-only prefix stability)!
  for (let i = 0; i < req1.messages.length; i += 1) {
    assert.deepEqual(req2.messages[i], req1.messages[i], `Prefix message[${i}] mutated between turns`);
  }
  // 3. New incremental skill-catalog update appended in Turn 2!
  const appendedMessages = req2.messages.slice(req1.messages.length);
  const appendedText = JSON.stringify(appendedMessages);
  assert.ok(appendedText.includes('hot-added'), `Turn 2 delta missing hot-added: ${appendedText}`);
  assert.ok(
    appendedText.includes('v2-hot-edited'),
    `Turn 2 delta missing updated description: ${appendedText}`,
  );
  assert.ok(
    appendedText.includes('<available_skills'),
    `Turn 2 delta missing <available_skills> update block: ${appendedText}`,
  );

  assert.deepEqual(pageErrors, [], `Desktop pageerrors: ${pageErrors.join('; ')}`);
  await context.close();
});
