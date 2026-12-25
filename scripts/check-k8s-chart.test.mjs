import assert from 'node:assert/strict';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';

import { checkK8sChart } from './check-k8s-chart.mjs';

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');

function cloneChartFixture(t) {
  const tmp = mkdtempSync(path.join(os.tmpdir(), 'agistack-k8s-chart-'));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  cpSync(path.join(REPO_ROOT, 'charts'), path.join(tmp, 'charts'), { recursive: true });
  cpSync(path.join(REPO_ROOT, 'deploy'), path.join(tmp, 'deploy'), { recursive: true });
  cpSync(path.join(REPO_ROOT, 'Cargo.toml'), path.join(tmp, 'Cargo.toml'));
  for (const df of ['Dockerfile', 'Dockerfile.operator', 'Dockerfile.backup']) {
    cpSync(path.join(REPO_ROOT, df), path.join(tmp, df));
  }
  return tmp;
}

function write(root, rel, content) {
  const full = path.join(root, rel);
  mkdirSync(path.dirname(full), { recursive: true });
  writeFileSync(full, content);
}

test('accepts the real repository Helm chart, CRDs, and examples', () => {
  const result = checkK8sChart(REPO_ROOT);
  assert.equal(result.ok, true, result.failures.join('\n'));
  assert.deepEqual(result.failures, []);
});

test('rejects Chart.yaml appVersion mismatch against workspace Cargo.toml', (t) => {
  const root = cloneChartFixture(t);
  const chartPath = path.join(root, 'charts/agistack-operator/Chart.yaml');
  const original = readFileSync(chartPath, 'utf8');
  writeFileSync(chartPath, original.replace(/appVersion:\s*"[^"]+"/, 'appVersion: "9.9.9"'));

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('appVersion')));
});

test('rejects malformed values.schema.json', (t) => {
  const root = cloneChartFixture(t);
  write(root, 'charts/agistack-operator/values.schema.json', '{ not valid json');

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('values.schema.json')));
});

test('rejects missing CRD file in charts/agistack-operator/crds/', (t) => {
  const root = cloneChartFixture(t);
  rmSync(path.join(root, 'charts/agistack-operator/crds/agistackrestores.yaml'));

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('agistackrestores.yaml')));
});

test('rejects Ingress template exposing metrics port 9090', (t) => {
  const root = cloneChartFixture(t);
  write(
    root,
    'charts/agistack-operator/templates/ingress-bad.yaml',
    `apiVersion: networking.k8s.io/v1
kind: Ingress
metadata:
  name: leaked-metrics
spec:
  rules:
    - host: metrics.example.com
      http:
        paths:
          - path: /metrics
            pathType: Prefix
            backend:
              service:
                name: agistack
                port:
                  number: 9090
`,
  );

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('9090')));
});

test('rejects templates passing secrets on CLI arguments', (t) => {
  const root = cloneChartFixture(t);
  const deployPath = path.join(root, 'charts/agistack-operator/templates/deployment.yaml');
  const original = readFileSync(deployPath, 'utf8');
  writeFileSync(deployPath, `${original}\n            - "--database-url=postgres://u:p@host/db"\n`);

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('secret') || f.includes('--database-url')));
});

test('rejects unbalanced Go template delimiters', (t) => {
  const root = cloneChartFixture(t);
  const svcPath = path.join(root, 'charts/agistack-operator/templates/service.yaml');
  const original = readFileSync(svcPath, 'utf8');
  writeFileSync(svcPath, `${original}\n# {{ unclosed\n`);

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('unbalanced')));
});

test('rejects example manifests missing required CRD fields or wrong apiVersion', (t) => {
  const root = cloneChartFixture(t);
  write(
    root,
    'deploy/examples/backup-adhoc.yaml',
    `apiVersion: agistack.io/v1alpha1
kind: AgiStackBackup
metadata:
  name: broken-backup
spec:
  includeS3Artifacts: true
`,
  );

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('clusterRef')));
});

test('rejects non-root security regression in values.yaml', (t) => {
  const root = cloneChartFixture(t);
  const valuesPath = path.join(root, 'charts/agistack-operator/values.yaml');
  const original = readFileSync(valuesPath, 'utf8');
  writeFileSync(valuesPath, original.replace(/runAsNonRoot:\s*true/g, 'runAsNonRoot: false'));

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('runAsNonRoot')));
});

test('executes helm lint and template matrix when helm runner is provided', (t) => {
  const root = cloneChartFixture(t);
  const calls = [];
  const fakeHelm = (args) => {
    calls.push(args);
    if (args[0] === 'version') return { status: 0, stdout: 'v3.17.0', stderr: '' };
    if (args[0] === 'lint') return { status: 0, stdout: '1 chart(s) linted, 0 chart(s) failed', stderr: '' };
    if (args[0] === 'template') {
      const joined = args.join(' ');
      if (joined.includes('watchNamespace=tenant-a')) {
        return {
          status: 0,
          stdout: `---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: test-op-agistack-operator
  namespace: tenant-a
---
apiVersion: rbac.authorization.k8s.io/v1
kind: RoleBinding
metadata:
  name: test-op-agistack-operator
  namespace: tenant-a
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: test-op-agistack-operator
spec:
  template:
    spec:
      containers:
        - name: operator
          args:
            - "run"
            - "--watch-namespace=tenant-a"
          securityContext:
            runAsNonRoot: true
            allowPrivilegeEscalation: false
          livenessProbe:
            httpGet:
              path: /healthz
          readinessProbe:
            httpGet:
              path: /readyz
`,
          stderr: '',
        };
      }
      if (joined.includes('replicaCount=2')) {
        return {
          status: 0,
          stdout: `---
apiVersion: policy/v1
kind: PodDisruptionBudget
metadata:
  name: test-op-agistack-operator
---
apiVersion: monitoring.coreos.com/v1
kind: ServiceMonitor
metadata:
  name: test-op-agistack-operator
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: test-op-agistack-operator
spec:
  replicas: 2
`,
          stderr: '',
        };
      }
      return {
        status: 0,
        stdout: `---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRole
metadata:
  name: test-op-agistack-operator
---
apiVersion: rbac.authorization.k8s.io/v1
kind: ClusterRoleBinding
metadata:
  name: test-op-agistack-operator
---
apiVersion: rbac.authorization.k8s.io/v1
kind: Role
metadata:
  name: test-op-agistack-operator-leader-election
  namespace: agistack-system
rules:
  - apiGroups: ["coordination.k8s.io"]
    resources: ["leases"]
---
apiVersion: apps/v1
kind: Deployment
metadata:
  name: test-op-agistack-operator
spec:
  template:
    spec:
      containers:
        - name: operator
          securityContext:
            runAsNonRoot: true
            allowPrivilegeEscalation: false
          livenessProbe:
            httpGet:
              path: /healthz
          readinessProbe:
            httpGet:
              path: /readyz
`,
        stderr: '',
      };
    }
    return { status: 1, stdout: '', stderr: 'unexpected helm command' };
  };

  const result = checkK8sChart(root, { execHelm: fakeHelm });
  assert.equal(result.ok, true, result.failures.join('\n'));
  assert.equal(result.helmExecuted, true);
  assert.ok(calls.some((c) => c[0] === 'lint'));
  assert.equal(calls.filter((c) => c[0] === 'template').length, 3);
});

test('rejects over-broad secrets RBAC verbs and wildcard permissions', (t) => {
  const root = cloneChartFixture(t);
  const helpersPath = path.join(root, 'charts/agistack-operator/templates/_helpers.tpl');
  const original = readFileSync(helpersPath, 'utf8');
  writeFileSync(
    helpersPath,
    original.replace(
      '  resources:\n    - secrets\n  verbs:\n    - get',
      '  resources:\n    - secrets\n  verbs:\n    - get\n    - list',
    ),
  );

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('secrets')));
});

test('rejects excess RBAC verbs on deployments, jobs, pods, leases, or core events', (t) => {
  const root = cloneChartFixture(t);
  const helpersPath = path.join(root, 'charts/agistack-operator/templates/_helpers.tpl');
  const rbacPath = path.join(root, 'charts/agistack-operator/templates/rbac.yaml');
  writeFileSync(
    helpersPath,
    readFileSync(helpersPath, 'utf8').replace(
      '  resources:\n    - deployments\n  verbs:\n    - get\n    - list\n    - watch\n    - create\n    - patch',
      '  resources:\n    - deployments\n  verbs:\n    - get\n    - list\n    - watch\n    - create\n    - patch\n    - delete',
    ),
  );
  writeFileSync(
    rbacPath,
    readFileSync(rbacPath, 'utf8').replace(
      '    resources:\n      - leases\n    verbs:\n      - get\n      - create\n      - update',
      '    resources:\n      - leases\n    verbs:\n      - get\n      - list\n      - watch\n      - create\n      - update\n      - patch',
    ),
  );

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('apps/deployments')));
  assert.ok(result.failures.some((f) => f.includes('coordination.k8s.io/leases')));
});

test('rejects AgiStack* examples using an invalid apiVersion', (t) => {
  const root = cloneChartFixture(t);
  const prodPath = path.join(root, 'deploy/examples/cluster-production.yaml');
  writeFileSync(
    prodPath,
    readFileSync(prodPath, 'utf8').replace('apiVersion: agistack.io/v1alpha1', 'apiVersion: agistack.io/v1beta1'),
  );
  const backupPath = path.join(root, 'deploy/examples/backup-adhoc.yaml');
  writeFileSync(
    backupPath,
    readFileSync(backupPath, 'utf8').replace('apiVersion: agistack.io/v1alpha1', 'apiVersion: example.com/v1'),
  );

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('cluster-production.yaml') && f.includes('agistack.io/v1beta1')));
  assert.ok(result.failures.some((f) => f.includes('backup-adhoc.yaml') && f.includes('example.com/v1')));
});

test('surfaces helm lint failures when helm runner returns non-zero', (t) => {
  const root = cloneChartFixture(t);
  const failingHelm = (args) => {
    if (args[0] === 'version') return { status: 0, stdout: 'v3.17.0', stderr: '' };
    if (args[0] === 'lint') return { status: 1, stdout: '', stderr: 'ERROR: broken template' };
    return { status: 1, stdout: '', stderr: 'render error' };
  };

  const result = checkK8sChart(root, { execHelm: failingHelm });
  assert.equal(result.ok, false);
  assert.equal(result.helmExecuted, true);
  assert.ok(result.failures.some((f) => f.includes('helm lint --strict failed')));
});

test('rejects pull-denied minio/mc image in dev-backing-services.yaml', (t) => {
  const root = cloneChartFixture(t);
  const devSvcPath = path.join(root, 'deploy/examples/dev-backing-services.yaml');
  const raw = readFileSync(devSvcPath, 'utf8');
  const idx = raw.lastIndexOf('image: pgsty/minio:latest');
  assert.ok(idx > 0, 'expected second pgsty/minio:latest in minio-init Job');
  writeFileSync(
    devSvcPath,
    `${raw.slice(0, idx)}image: minio/mc:RELEASE.2025-04-16T18-13-26Z${raw.slice(idx + 'image: pgsty/minio:latest'.length)}`,
  );

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('minio/mc')));
});

test('rejects AgiStackCluster examples downgrading bootstrapAdmin.role below superadmin', (t) => {
  const root = cloneChartFixture(t);
  const devPath = path.join(root, 'deploy/examples/cluster-dev.yaml');
  const raw = readFileSync(devPath, 'utf8');
  writeFileSync(devPath, raw.replace(/role:\s*superadmin/, 'role: admin'));

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(result.failures.some((f) => f.includes('bootstrapAdmin.role')));
});

test('rejects Dockerfile.operator or Dockerfile.backup omitting a Cargo workspace member', (t) => {
  const root = cloneChartFixture(t);
  for (const df of ['Dockerfile.operator', 'Dockerfile.backup']) {
    const dfPath = path.join(root, df);
    const stripped = readFileSync(dfPath, 'utf8').replace(/^COPY apps\/plugin-host apps\/plugin-host\r?\n/m, '');
    writeFileSync(dfPath, stripped);
  }
  const cargoPath = path.join(root, 'Cargo.toml');
  const cargo = readFileSync(cargoPath, 'utf8');
  writeFileSync(
    cargoPath,
    cargo.replace('"apps/operator",', '"apps/operator",\n    "apps/synthetic-member",'),
  );

  const result = checkK8sChart(root, { runHelm: false });
  assert.equal(result.ok, false);
  assert.ok(
    result.failures.some((f) => f.includes('Dockerfile.operator') && f.includes('apps/plugin-host')),
    result.failures.join('\n'),
  );
  assert.ok(
    result.failures.some((f) => f.includes('Dockerfile.backup') && f.includes('apps/plugin-host')),
    result.failures.join('\n'),
  );
  assert.ok(
    result.failures.some((f) => f.includes('Dockerfile:') && f.includes('apps/synthetic-member')),
    result.failures.join('\n'),
  );
});
