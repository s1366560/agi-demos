import assert from 'node:assert/strict';
import test from 'node:test';
import { report } from './ci-timings.mjs';

function run(id, head = String(id), conclusion = 'success') {
  return { id, head_sha: head, run_attempt: 1, status: 'completed', conclusion, pull_requests: [{number:id}] };
}

const time = minute => new Date(minute * 60_000).toISOString();
const job = (start, end) => ({ started_at: time(start), completed_at: time(end), conclusion: 'success' });
const runs = workflow_runs => ({ workflow_runs, total_count: workflow_runs.length });
const jobs = (...jobs) => ({ jobs, total_count: jobs.length });

test('pairs the latest market run and CI attempt, summing parallel jobs but measuring elapsed time once', () => {
  const calls = [];
  const output = report({}, path => {
    calls.push(path);
    if (path.includes('ci.yml')) return runs([{ ...run(4), run_attempt: 2 }, run(3), run(2, '4')]);
    if (path.includes('head_sha=4')) return runs([run(7, '4'), run(6, '4', 'failure')]);
    if (path.includes('head_sha=3')) return runs([]);
    if (path.includes('/4/attempts/2/jobs')) return jobs(job(1, 6), job(2, 5));
    if (path.includes('/7/attempts/1/jobs')) return jobs(job(5, 8), { conclusion: 'skipped' });
    if (path.includes('/3/attempts/1/jobs')) return jobs(job(1, 4));
    assert.fail(path);
  });
  assert.equal(calls.length, 6);
  assert.equal('cancelled' in output, false);
  assert.deepEqual(output.samples.map(s => [s.ci, s.market, s.wallSeconds, s.runnerMinutes]), [
    [4, 7, 420, 11], [3, null, 180, 3],
  ]);
  assert.deepEqual(output.all.wallSeconds, { p50: 300, p90: 420 });
  assert.deepEqual(output.all.runnerMinutes, { p50: 7, p90: 11 });
  assert.equal(output.withMarket.count, 1);
  assert.equal(output.ciOnly.count, 1);
});

test('filters by CI creation, discards stale heads and excludes pending or failed workflows', () => {
  const output = report({ since: time(1), until: time(5), limit: '1' }, path => {
    if (path.includes('ci.yml')) {
      assert.match(decodeURIComponent(path), /created=1970-01-01T00:01:00Z\.\.1970-01-01T00:05:00Z/);
      const pull_requests = [{ number: 12 }];
      return runs([{...run(6, '6', 'cancelled'), pull_requests}, {...run(5), pull_requests},
        run(4), run(3), run(2), run(1)]);
    }
    if (path.includes('head_sha=4')) return runs([run(8, '4', 'failure'), run(7, '4')]);
    if (path.includes('head_sha=3')) return runs([{ ...run(9, '3'), status: 'queued', conclusion: null }]);
    if (path.includes('head_sha=2')) return runs([]);
    if (path.includes('/2/attempts/1/jobs')) return jobs(job(1, 2));
    assert.fail(path);
  });
  assert.deepEqual(output.samples.map(s => s.ci), [2]);
  assert.equal(output.withMarket.count, 0);
  assert.deepEqual(output.excluded, {ci:{cancelled:1}, market:{failure:1, queued:1}});
});

test('missing job data and invalid stage boundaries fail visibly', () => {
  for (const data of [jobs(), jobs({ conclusion: 'skipped' }), jobs({ ...job(0, 1), completed_at: null })]) {
    assert.throws(() => report({}, path => {
      if (path.includes('ci.yml')) return runs([run(1)]);
      if (path.includes('head_sha=1')) return runs([]);
      return data;
    }), /jobs|timestamp/i);
  }
  const noApi = () => assert.fail('Unexpected API call');
  assert.throws(() => report({ since: time(2), until: time(1) }, noApi), /since/i);
  assert.throws(() => report({ since: '2026-02-30' }, noApi), /UTC/i);
  assert.throws(() => report({ limit: '0' }, noApi), /limit/i);
  assert.throws(() => report({}, () => ({total_count: 2, workflow_runs: []})), /incomplete/i);
});

test('uses whole UTC calendar days and reads the next page after cancelled runs', () => {
  const output = report({ since: '2026-12-21', until: '2026-12-21' }, path => {
    if (path.includes('ci.yml')) {
      assert.match(decodeURIComponent(path), /created=2026-12-21T00:00:00Z\.\.2026-12-21T23:59:59Z/);
      if (path.endsWith('page=1')) {
        return { total_count: 101, workflow_runs: Array.from({length: 100}, (_, i) => run(i, String(i), 'cancelled')) };
      }
      assert.ok(path.endsWith('page=2'));
      return { total_count: 101, workflow_runs: [run(100)] };
    }
    if (path.includes('head_sha=100')) return runs([]);
    if (path.includes('/100/attempts/1/jobs')) return jobs(job(1, 2));
    assert.fail(path);
  });
  assert.equal(output.all.count, 1);
});

test('reports start delay and cache matches without downloading logs', () => {
  const output = report({}, path => {
    if (path.includes('ci.yml')) return runs([{ ...run(1), created_at: time(1) }]);
    if (path.includes('head_sha=1')) return runs([]);
    if (path.includes('/1/attempts/1/jobs')) {
      return jobs(
        {...job(2, 4), name:'Warm', steps:[{name:'Exact Cargo cache hit', conclusion:'success'}]},
        {...job(3, 5), name:'Cold', steps:[{name:'Exact Cargo cache hit', conclusion:'skipped'}]},
        {...job(6, 7), name:'Gate'},
      );
    }
    assert.fail(path);
  });
  assert.equal(output.samples[0].ciStartDelaySeconds, 60);
  assert.deepEqual(output.samples[0].jobs.map(j => [j.name, j.seconds, j.cargoCacheHit]), [
    ['Warm', 120, true], ['Cold', 120, false], ['Gate', 60, null],
  ]);
});

test('resolves merged PRs by their final head even when GitHub omits the run association', () => {
  const output = report({}, path => {
    if (path.includes('ci.yml')) return runs([4, 3, 2].map(id => ({
      ...run(id), created_at: time(id), pull_requests: [],
    })));
    if (path.startsWith('pulls?')) return [
      {number: 12, head: {sha: '4'}, updated_at: time(6)},
      {number: 11, head: {sha: '2'}, updated_at: time(5)},
    ];
    if (path.includes('head_sha=3')) assert.fail('superseded PR head');
    if (path.includes('head_sha=')) return runs([]);
    if (path.endsWith('jobs?per_page=100&page=1')) return jobs(job(5, 8));
    assert.fail(path);
  });
  assert.deepEqual(output.samples.map(s => s.pr), [12, 11]);
});

test('cancelled cost requires a bounded window before making requests', () => {
  for (const bounds of [{}, { since: time(1) }, { until: time(2) }]) {
    assert.throws(() => report({ cancelled: true, ...bounds }, path => assert.fail(path)),
      /--since.*--until/);
  }
});

test('counts cancelled runs by workflow independently of the sample limit and PR head lookup', () => {
  const old = { ...run(3, 'old', 'cancelled'), pull_requests: [] };
  const output = report({ since: time(1), until: time(9), limit: 1, cancelled: true }, path => {
    if (path.includes('status=cancelled')) {
      assert.match(path, /event=pull_request/);
      assert.match(decodeURIComponent(path), /created=1970-01-01T00:01:00Z\.\.1970-01-01T00:09:00Z/);
      if (path.includes('ci.yml')) return runs([run(4), old, old, run(2, 'old', 'cancelled')]);
      if (path.includes('plugin-market-index.yml')) {
        return runs([{ ...old, id: 6, run_attempt: 2 }, { ...old, id: 5 }]);
      }
    }
    if (path.includes('ci.yml')) return runs([run(4), old]);
    if (path.includes('head_sha=4')) return runs([]);
    if (path.includes('/4/attempts/1/jobs')) return jobs(job(2, 5));
    if (path.includes('/3/attempts/1/jobs')) return jobs(
      { ...job(1, 4), runner_id: 12 },
      { ...job(2, 3), steps: [{}], conclusion: 'cancelled' },
      { ...job(3, 5), steps: [{}], conclusion: 'skipped' },
      { started_at: null, steps: [], conclusion: 'cancelled' },
      { ...job(5, 4), steps: [], runner_id: null, conclusion: 'cancelled' },
    );
    if (path.includes('/2/attempts/1/jobs')) return jobs();
    if (path.includes('/5/attempts/1/jobs')) return jobs({ ...job(4, 6), steps: [{}] });
    assert.fail(path);
  });
  assert.equal(output.all.count, 1);
  assert.equal(output.all.runnerMinutes.p50, 3);
  assert.deepEqual(output.cancelled, {
    ci: { count: 2, runnerMinutes: 4, excludedReruns: 0 },
    market: { count: 1, runnerMinutes: 2, excludedReruns: 1 },
  });
});

test('isolates market time beyond CI and separates legacy builds from read-only checks', () => {
  const step = (name, start, end) => ({ name, ...job(start, end) });
  const output = report({}, path => {
    if (path.includes('ci.yml')) return runs([run(3), run(2), run(1)]);
    if (path.includes('head_sha=3')) return runs([run(5)]);
    if (path.includes('head_sha=2')) return runs([run(4)]);
    if (path.includes('head_sha=1')) return runs([]);
    if (path.includes('/5/attempts/')) return jobs({ ...job(3, 12), steps: [
      { name: 'Exact Cargo cache hit', conclusion: 'success' },
      step('Build agistack-host CLI', 3, 5),
      { name: 'Build curated exporter', conclusion: 'skipped' },
      step('Generate and verify static market index', 6, 12),
    ] });
    if (path.includes('/4/attempts/')) return jobs({ ...job(3, 9), steps: [
      step('Build agistack-host CLI and curated exporter', 3, 8),
      step('Generate and verify static market index', 8, 9),
    ] });
    if (path.includes('/attempts/')) return jobs(job(1, 10), job(2, 6));
    assert.fail(path);
  });
  const [current, legacy, ciOnly] = output.samples;
  assert.deepEqual(current.marketTiming, { afterCiSeconds: 120, hostSeconds: 120, indexSeconds: 360 });
  assert.equal(current.jobs.at(-1).cargoCacheHit, true);
  assert.deepEqual(legacy.marketTiming, { afterCiSeconds: 0, hostAndExporterSeconds: 300, indexSeconds: 60 });
  assert.equal(ciOnly.marketTiming, null);
});
