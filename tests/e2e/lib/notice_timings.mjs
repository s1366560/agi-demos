import { chat } from './plugin_frames.mjs';
// AGISTACK_NOTICE_SAMPLES=5 node --test tests/e2e/plugin_notifications.mjs
// Reopen the same unsettled fixture on each launch without posting another review.
import assert from 'node:assert/strict';
import { writeFile } from 'node:fs/promises';
import { join } from 'node:path';

async function clickToFrame(page, button, selector) {
  await button.evaluate((node, target) => {
    window.noticeElapsed = undefined;
    node.addEventListener('click', () => {
      const start = performance.now();
      function frame() {
        if (document.querySelector(target)?.getClientRects().length) window.noticeElapsed = performance.now() - start;
        else requestAnimationFrame(frame);
      }
      requestAnimationFrame(frame);
    }, { capture: true, once: true });
  }, selector);
  await button.click();
  await page.waitForFunction(() => Number.isFinite(window.noticeElapsed));
  return page.evaluate(() => window.noticeElapsed);
}

// Measure the first rendered badge after the real pending GET. Startup includes
// host and client launch, automatic Cloud login and the initial page load.
function firstBadge(page, start) {
  return page.waitForFunction((started) => {
    if (!document.querySelector('.host-bell-dot')?.getClientRects().length) return;
    const read = performance.getEntriesByType('resource').find((entry) =>
      entry.name.endsWith('/operations/pending-notices') && entry.responseEnd > 0);
    if (read) return { restartToBadge: Date.now() - started, responseToBadge: performance.now() - read.responseEnd };
  }, start).then((result) => result.jsonValue());
}

export async function sampleNotices(t, run, selectOther, count) {
  assert.ok(Number.isInteger(count) && count > 0);
  const samples = [];
  let output;
  for (let i = 0; i < count; i++) {
    await run(async (page, _, dir, _native, startup) => {
      const button = '.host-notifications article .notice-row button';
      const selected = '.tool-review fieldset[data-selected=true]';
      const bellToPanel = await clickToFrame(page, page.locator('[data-chat-slot="header"] .host-bell:visible'), button);
      assert.equal(await page.locator(button).count(), 1);
      const start = await page.evaluate(()=>performance.timeOrigin+performance.now());
      await page.locator(button).click();
      await chat(page).locator(selected).waitFor();
      const actionToRecord = await chat(page).locator(selected).evaluate(()=>
        new Promise(resolve=>requestAnimationFrame(()=>resolve(performance.timeOrigin+performance.now())))) - start;
      assert.match(await chat(page).locator(selected + ' legend').innerText(), /3/);
      samples.push({ ...startup, bellToPanel, actionToRecord });
      output = dir && join(dir, 'notification-timings.json');
      await selectOther(page);
    }, firstBadge);
  }
  const metrics = {};
  for (const key of Object.keys(samples[0])) {
    const times = samples.map(row => Number(row[key].toFixed(1)));
    const sorted = [...times].sort((a, b) => a - b);
    const median = (sorted[Math.floor((count - 1) / 2)] + sorted[Math.floor(count / 2)]) / 2;
    metrics[key] = { times, median, p95: sorted[Math.ceil(count * 0.95) - 1] };
  }
  const report = { unit: 'ms', count, metrics };
  t.diagnostic(JSON.stringify(report));
  if (output) await writeFile(output, JSON.stringify(report, null, 2) + '\n');
}
