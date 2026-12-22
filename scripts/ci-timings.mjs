// Run from this checkout with an authenticated gh CLI. The window is inclusive
// and applies to CI creation. Look up the companion workflow by head separately
// so a delayed market check cannot fall outside the window.
import { execFileSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import { parseArgs } from 'node:util';

function github(path) {
  return JSON.parse(execFileSync('gh', ['api', '--method', 'GET', 'repos/{owner}/{repo}/' + path], {
    encoding: 'utf8', maxBuffer: 16 * 1024 * 1024,
  }));
}

// GitHub often clears pull_requests on a run after merging. Resolve these
// against the current PR heads, skipping superseded commits on the same PR.
function pullLookup(api) {
  const heads = new Map();
  let page = 1;
  let oldest = Infinity;
  return run => {
    if (run.pull_requests?.length) return run.pull_requests[0].number;
    while (!heads.has(run.head_sha) && oldest >= Date.parse(run.created_at)) {
      const rows = api('pulls?state=all&sort=updated&direction=desc&per_page=100&page=' + page++);
      for (const pr of rows) heads.set(pr.head.sha, pr.number);
      oldest = rows.length < 100 ? -Infinity : Date.parse(rows.at(-1).updated_at);
    }
    return heads.get(run.head_sha);
  };
}

function* list(api, path, key) {
  const separator = path.includes('?') ? '&' : '?';
  for (let page = 1; ; page++) {
    const data = api(`${path}${separator}per_page=100&page=${page}`);
    const rows = data[key];
    if (!Array.isArray(rows) || !Number.isInteger(data.total_count)) throw new Error('Missing ' + key);
    yield* rows;
    if ((page - 1) * 100 + rows.length >= data.total_count) return;
    if (rows.length < 100 || page >= 10) throw new Error('Incomplete ' + key + ' listing. Narrow the date range.');
  }
}

function timing(api, run) {
  const path = `actions/runs/${run.id}/attempts/${run.run_attempt}/jobs`;
  const cancelled = run.conclusion === 'cancelled';
  // A cancelled workflow can have empty, timestamped jobs that never got a runner.
  const active = [...list(api, path, 'jobs')].filter(job => job.conclusion !== 'skipped'
    && (!cancelled || (job.started_at && (job.runner_id || job.steps?.length))));
  if (!active.length && !cancelled) throw new Error('No executed jobs in run ' + run.id);
  return active.map(job => {
    const start = Date.parse(job.started_at);
    const end = Date.parse(job.completed_at);
    if (!(end >= start)) throw new Error('Invalid job timestamps in run ' + run.id);
    const hit = job.steps?.find(step => step.name === 'Exact Cargo cache hit');
    return { name: job.name, start, end, steps: job.steps ?? [], cargoCacheHit: hit ? hit.conclusion === 'success' : null };
  });
}

function marketTiming(ci, market) {
  if (!market.length) return null;
  const last = jobs => Math.max(...jobs.map(job => job.end));
  const result = { afterCiSeconds: Math.max(0, last(market) - last(ci)) / 1000 };
  // Before the exporter became publish-only, GitHub recorded a single build step.
  const fields = new Map([
    ['Build agistack-host CLI and curated exporter', 'hostAndExporterSeconds'],
    ['Build agistack-host CLI', 'hostSeconds'],
    ['Build curated exporter', 'exporterSeconds'],
    ['Generate and verify static market index', 'indexSeconds'],
  ]);
  for (const step of market.flatMap(job => job.steps)) {
    const field = fields.get(step.name);
    if (!field || step.conclusion !== 'success') continue;
    const elapsed = Date.parse(step.completed_at) - Date.parse(step.started_at);
    if (elapsed >= 0) result[field] = elapsed / 1000;
  }
  return result;
}

// Superseded heads can lose their PR association. Count by workflow run ID,
// without assuming why the run was cancelled or applying the success limit.
function cancelledCost(api, path) {
  const ids = new Set();
  let total = 0;
  let excludedReruns = 0;
  for (const run of list(api, path + '&status=cancelled', 'workflow_runs')) {
    if (run.conclusion !== 'cancelled' || ids.has(run.id)) continue;
    ids.add(run.id);
    // Partial retries can include jobs inherited from an earlier attempt.
    if (run.run_attempt > 1) {
      excludedReruns++;
      continue;
    }
    for (const job of timing(api, run)) total += job.end - job.start;
  }
  return { count: ids.size - excludedReruns, runnerMinutes: Number((total / 60000).toFixed(2)), excludedReruns };
}

function startDelay(run, jobs) {
  // Creation precedes the original attempt, so it cannot measure a rerun's queue.
  if (run?.run_attempt !== 1 || !run.created_at) return null;
  return (Math.min(...jobs.map(j => j.start)) - Date.parse(run.created_at)) / 1000;
}

function summarize(samples) {
  const count = samples.length;
  if (!count) return { count };
  function percentiles(key) {
    const sorted = samples.map(s => s[key]).sort((a, b) => a - b);
    const p50 = (sorted[Math.floor((count - 1) / 2)] + sorted[Math.floor(count / 2)]) / 2;
    return { p50, p90: sorted[Math.ceil(0.9 * count) - 1] };
  }
  return { count, wallSeconds: percentiles('wallSeconds'), runnerMinutes: percentiles('runnerMinutes') };
}

function utc(input, endOfDay = false) {
  if (input === undefined) return undefined;
  const iso = input.length === 10 ? input + (endOfDay ? 'T23:59:59Z' : 'T00:00:00Z') : input;
  const date = new Date(iso);
  if (date.getUTCMilliseconds() !== 0 || date.toISOString().replace('.000Z', 'Z') !== iso.replace('.000Z', 'Z')) {
    throw new Error('Expected a UTC date or timestamp, e.g. 2026-12-21T07:00:00Z');
  }
  return date.toISOString().replace('.000Z', 'Z');
}

function successful(run, excluded) {
  if (run.status === 'completed' && run.conclusion === 'success') return true;
  const reason = run.conclusion ?? run.status;
  excluded[reason] = (excluded[reason] ?? 0) + 1;
  return false;
}

export function report(options, api = github) {
  const limit = Number(options.limit ?? 10);
  if (!Number.isSafeInteger(limit) || limit < 1) throw new Error('--limit must be a positive integer');
  const since = utc(options.since);
  const until = utc(options.until, true);
  if (options.cancelled && !(since && until)) throw new Error('--cancelled requires --since and --until');
  if (since && until && since > until) throw new Error('--since must precede --until');
  const range = since && until ? since + '..' + until : since ? '>=' + since : until && '<=' + until;
  const created = range ? '&created=' + encodeURIComponent(range) : '';
  const ci = 'actions/workflows/ci.yml/runs?event=pull_request' + created;
  const market = 'actions/workflows/plugin-market-index.yml/runs?event=pull_request';
  const pullNumber = pullLookup(api);
  const samples = [];
  const excluded = { ci: {}, market: {} };
  const heads = new Set();
  const prs = new Set();
  // GitHub lists runs newest first. Mark the head before testing success so a
  // cancellation or failure cannot silently fall back to an older green run.
  for (const run of list(api, ci, 'workflow_runs')) {
    const pr = pullNumber(run);
    if (!pr || heads.has(run.head_sha) || prs.has(pr)) continue;
    heads.add(run.head_sha);
    prs.add(pr);
    if (!successful(run, excluded.ci)) continue;
    const [companion] = list(api, market + '&head_sha=' + run.head_sha, 'workflow_runs');
    if (companion && !successful(companion, excluded.market)) continue;
    const ciJobs = timing(api, run);
    const marketJobs = companion ? timing(api, companion) : [];
    const jobs = [...ciJobs, ...marketJobs];
    const span = Math.max(...jobs.map(j => j.end)) - Math.min(...jobs.map(j => j.start));
    const total = jobs.reduce((sum, j) => sum + j.end - j.start, 0);
    samples.push({
      pr, head: run.head_sha, ci: run.id, market: companion?.id ?? null,
      ciAttempt: run.run_attempt, marketAttempt: companion?.run_attempt ?? null,
      ciStartDelaySeconds: startDelay(run, ciJobs),
      marketStartDelaySeconds: startDelay(companion, marketJobs),
      marketTiming: marketTiming(ciJobs, marketJobs),
      wallSeconds: span / 1000, runnerMinutes: Number((total / 60000).toFixed(2)),
      jobs: jobs.map(({ name, start, end, cargoCacheHit }) => ({
        name, seconds: (end - start) / 1000, cargoCacheHit,
      })),
    });
    if (samples.length === limit) break;
  }
  const result = {
    samples, excluded, all: summarize(samples),
    withMarket: summarize(samples.filter(s => s.market)),
    ciOnly: summarize(samples.filter(s => !s.market)),
  };
  if (options.cancelled) {
    result.cancelled = { ci: cancelledCost(api, ci), market: cancelledCost(api, market + created) };
  }
  return result;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const { values } = parseArgs({ options: {
    since: { type: 'string' }, until: { type: 'string' }, limit: { type: 'string' },
    cancelled: { type: 'boolean' }, help: { type: 'boolean' },
  } });
  if (values.help) {
    console.log('node scripts/ci-timings.mjs [--since UTC] [--until UTC] [--limit 10] [--cancelled]');
    console.log('Elapsed time starts with the first job. Runner minutes sum executed jobs before billing adjustments.');
    console.log('--cancelled requires --since and --until. It counts first-attempt cancellations by workflow creation time, regardless of --limit.');
  } else {
    console.log(JSON.stringify(report(values), null, 2));
  }
}
