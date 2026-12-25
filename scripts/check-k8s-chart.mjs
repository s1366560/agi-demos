#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import { checkDockerfilesWorkspaceMembers } from './lib/dockerfile-workspace.mjs';

const CHART_REL = 'charts/agistack-operator';
const EXAMPLES_REL = 'deploy/examples';

const EXPECTED_CRDS = {
  'agistackclusters.yaml': {
    name: 'agistackclusters.agistack.io',
    kind: 'AgiStackCluster',
  },
  'agistackbackups.yaml': {
    name: 'agistackbackups.agistack.io',
    kind: 'AgiStackBackup',
  },
  'agistackrestores.yaml': {
    name: 'agistackrestores.agistack.io',
    kind: 'AgiStackRestore',
  },
};

const REQUIRED_TEMPLATES = [
  '_helpers.tpl',
  'serviceaccount.yaml',
  'rbac.yaml',
  'deployment.yaml',
  'pdb.yaml',
  'service.yaml',
  'servicemonitor.yaml',
  'NOTES.txt',
];

const REQUIRED_VALUES_KEYS = [
  'replicaCount',
  'image',
  'watchNamespace',
  'defaultBackupToolsImage',
  'leaderElection',
  'metrics',
  'serviceAccount',
  'rbac',
  'service',
  'serviceMonitor',
  'pdb',
  'podSecurityContext',
  'securityContext',
  'resources',
  'terminationGracePeriodSeconds',
];

const REQUIRED_EXAMPLES = [
  'cluster-production.yaml',
  'dev-backing-services.yaml',
  'cluster-dev.yaml',
  'backup-adhoc.yaml',
  'restore.yaml',
];

const FORBIDDEN_SECRET_ARG_RE =
  /--(?:secret-key|vault-master-key|database-url|db-password|password|api-key|access-key|secret-access-key|session-token)(?:=|\s|["'])|\b(?:SECRET_KEY|DATABASE_URL|AGISTACK_VAULT_MASTER_KEY|PGPASSWORD)=/i;

const EMOJI_RE = /\p{Emoji_Presentation}/gu;

function readText(repoRoot, rel, failures) {
  const full = path.join(repoRoot, rel);
  if (!existsSync(full)) {
    failures.push(`${rel}: required file is missing`);
    return null;
  }
  return readFileSync(full, 'utf8');
}

function stripYamlComments(text) {
  return text
    .split(/\r?\n/)
    .map((line) => {
      if (line.trimStart().startsWith('#')) return '';
      return line;
    })
    .join('\n');
}

function splitYamlDocuments(content) {
  const parts = content.split(/^---\s*$/m);
  const docs = [];
  for (const part of parts) {
    const active = stripYamlComments(part).trim();
    if (active.length > 0) docs.push(active);
  }
  return docs;
}

function extractTopLevelBlock(yamlText, key) {
  const lines = yamlText.split(/\r?\n/);
  const headerRe = new RegExp(`^${key}:\\s*(?:#.*)?$`);
  let inBlock = false;
  const body = [];
  for (const line of lines) {
    if (!inBlock) {
      if (headerRe.test(line)) {
        inBlock = true;
      }
      continue;
    }
    if (line.trim() !== '' && !line.startsWith(' ') && !line.startsWith('#')) {
      break;
    }
    body.push(line);
  }
  return inBlock ? body.join('\n') : null;
}

function parseWorkspaceVersion(repoRoot) {
  const cargoPath = path.join(repoRoot, 'Cargo.toml');
  if (!existsSync(cargoPath)) return null;
  const content = readFileSync(cargoPath, 'utf8');
  const lines = content.split(/\r?\n/);
  let inWsPkg = false;
  for (const line of lines) {
    const trimmed = line.trim();
    if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
      inWsPkg = trimmed === '[workspace.package]';
      continue;
    }
    if (inWsPkg) {
      const m = trimmed.match(/^version\s*=\s*"([^"]+)"/);
      if (m) return m[1];
    }
  }
  return null;
}

function checkBalancedGoTemplates(rel, content, failures) {
  let depth = 0;
  for (let i = 0; i < content.length - 1; i += 1) {
    if (content[i] === '{' && content[i + 1] === '{') {
      depth += 1;
      if (depth > 1) {
        failures.push(`${rel}: unbalanced/nested Go template delimiter '{{'`);
        return;
      }
      i += 1;
    } else if (content[i] === '}' && content[i + 1] === '}') {
      depth -= 1;
      if (depth < 0) {
        failures.push(`${rel}: unbalanced Go template closing delimiter '}}'`);
        return;
      }
      i += 1;
    }
  }
  if (depth !== 0) {
    failures.push(`${rel}: unbalanced Go template delimiters (unclosed '{{')`);
  }
}

function checkNoIngressMetricsLeak(rel, docText, failures) {
  if (!/^kind:\s*Ingress\b/m.test(docText)) return;
  if (/(?:number|port):\s*9090\b|\bname:\s*['"]?metrics['"]?\b/m.test(docText)) {
    failures.push(`${rel}: Ingress must never expose internal metrics port 9090`);
  }
}

function checkChartYaml(repoRoot, failures) {
  const rel = `${CHART_REL}/Chart.yaml`;
  const raw = readText(repoRoot, rel, failures);
  if (raw === null) return;

  const active = stripYamlComments(raw);
  if (!/^apiVersion:\s*v2\s*$/m.test(active)) {
    failures.push(`${rel}: expected apiVersion: v2`);
  }
  if (!/^name:\s*agistack-operator\s*$/m.test(active)) {
    failures.push(`${rel}: expected name: agistack-operator`);
  }
  if (!/^type:\s*application\s*$/m.test(active)) {
    failures.push(`${rel}: expected type: application`);
  }
  const version = active.match(/^version:\s*['"]?([0-9]+\.[0-9]+\.[0-9]+(?:-[^\s'"]+)?)['"]?\s*$/m)?.[1];
  if (!version) {
    failures.push(`${rel}: missing valid SemVer version`);
  }
  const appVersion = active.match(/^appVersion:\s*['"]?([^\s'"]+)['"]?\s*$/m)?.[1];
  if (!appVersion) {
    failures.push(`${rel}: missing appVersion`);
  } else {
    const wsVersion = parseWorkspaceVersion(repoRoot);
    if (wsVersion && appVersion !== wsVersion) {
      failures.push(`${rel}: appVersion "${appVersion}" does not match Cargo.toml workspace version "${wsVersion}"`);
    }
  }
}

function checkValuesAndSchema(repoRoot, failures) {
  const valuesRel = `${CHART_REL}/values.yaml`;
  const schemaRel = `${CHART_REL}/values.schema.json`;
  const valuesRaw = readText(repoRoot, valuesRel, failures);
  const schemaRaw = readText(repoRoot, schemaRel, failures);

  let schema = null;
  if (schemaRaw !== null) {
    try {
      schema = JSON.parse(schemaRaw);
      if (schema.type !== 'object' || typeof schema.properties !== 'object' || schema.properties === null) {
        failures.push(`${schemaRel}: root schema must declare type="object" and properties`);
      }
      if (!schema.$schema) {
        failures.push(`${schemaRel}: missing $schema URI`);
      }
    } catch (err) {
      failures.push(`${schemaRel}: invalid JSON (${err.message})`);
    }
  }

  if (valuesRaw === null) return;
  const active = stripYamlComments(valuesRaw);

  for (const key of REQUIRED_VALUES_KEYS) {
    if (!new RegExp(`^${key}:`, 'm').test(active)) {
      failures.push(`${valuesRel}: missing required top-level key '${key}'`);
    }
    if (schema?.properties && !(key in schema.properties)) {
      failures.push(`${schemaRel}: missing schema property definition for '${key}'`);
    }
  }

  const podSec = extractTopLevelBlock(active, 'podSecurityContext');
  if (!podSec || !/\brunAsNonRoot:\s*true\b/.test(podSec)) {
    failures.push(`${valuesRel}: podSecurityContext must enforce runAsNonRoot: true`);
  }
  if (!podSec || !/\brunAsUser:\s*10001\b/.test(podSec) || !/\brunAsGroup:\s*10001\b/.test(podSec)) {
    failures.push(`${valuesRel}: podSecurityContext must set runAsUser: 10001 and runAsGroup: 10001`);
  }

  const ctrSec = extractTopLevelBlock(active, 'securityContext');
  if (!ctrSec || !/\brunAsNonRoot:\s*true\b/.test(ctrSec)) {
    failures.push(`${valuesRel}: securityContext must enforce runAsNonRoot: true`);
  }
  if (!ctrSec || !/\ballowPrivilegeEscalation:\s*false\b/.test(ctrSec)) {
    failures.push(`${valuesRel}: securityContext must enforce allowPrivilegeEscalation: false`);
  }
  if (!ctrSec || !/\bdrop:\s*\n\s*-\s*ALL\b/.test(ctrSec)) {
    failures.push(`${valuesRel}: securityContext must drop ALL capabilities`);
  }
  if (!ctrSec || !/\btype:\s*RuntimeDefault\b/.test(ctrSec)) {
    failures.push(`${valuesRel}: securityContext must set seccompProfile.type: RuntimeDefault`);
  }
}

function checkCrds(repoRoot, failures) {
  const crdDir = path.join(repoRoot, CHART_REL, 'crds');
  if (!existsSync(crdDir)) {
    failures.push(`${CHART_REL}/crds: directory is missing`);
    return;
  }

  const files = readdirSync(crdDir).filter((f) => /\.(ya?ml)$/.test(f)).sort();
  const expectedFiles = Object.keys(EXPECTED_CRDS).sort();
  for (const expected of expectedFiles) {
    if (!files.includes(expected)) {
      failures.push(`${CHART_REL}/crds/${expected}: missing generated CRD file`);
    }
  }
  for (const actual of files) {
    if (!expectedFiles.includes(actual)) {
      failures.push(`${CHART_REL}/crds/${actual}: unexpected extra CRD file`);
    }
  }

  for (const [file, spec] of Object.entries(EXPECTED_CRDS)) {
    const rel = `${CHART_REL}/crds/${file}`;
    const raw = readText(repoRoot, rel, failures);
    if (raw === null) continue;
    const active = stripYamlComments(raw);
    if (!/^apiVersion:\s*apiextensions\.k8s\.io\/v1\b/m.test(active)) {
      failures.push(`${rel}: expected apiVersion: apiextensions.k8s.io/v1`);
    }
    if (!/^kind:\s*CustomResourceDefinition\b/m.test(active)) {
      failures.push(`${rel}: expected kind: CustomResourceDefinition`);
    }
    if (!new RegExp(`^\\s+name:\\s*${spec.name.replaceAll('.', '\\.')}\\s*$`, 'm').test(active)) {
      failures.push(`${rel}: expected metadata.name '${spec.name}'`);
    }
    if (!/^\s+group:\s*agistack\.io\s*$/m.test(active)) {
      failures.push(`${rel}: expected spec.group: agistack.io`);
    }
    if (!new RegExp(`^\\s+kind:\\s*${spec.kind}\\s*$`, 'm').test(active)) {
      failures.push(`${rel}: expected spec.names.kind '${spec.kind}'`);
    }
    if (!/^\s+scope:\s*Namespaced\s*$/m.test(active)) {
      failures.push(`${rel}: expected spec.scope: Namespaced`);
    }
    if (!/^\s+status:\s*\{\s*\}\s*$/m.test(active)) {
      failures.push(`${rel}: CRD must enable status subresource`);
    }
  }
}

function parseRbacRules(content) {
  const rules = [];
  let current = null;
  let section = null;
  for (const rawLine of content.split(/\r?\n/)) {
    const trimmed = rawLine.trim();
    if (!trimmed || trimmed.startsWith('#') || trimmed.startsWith('{{')) continue;
    if (trimmed === '---') {
      current = null;
      section = null;
      continue;
    }
    if (/^-\s*apiGroups:\s*$/.test(trimmed)) {
      current = { apiGroups: [], resources: [], verbs: [] };
      rules.push(current);
      section = 'apiGroups';
      continue;
    }
    if (!current) continue;
    if (/^resources:\s*$/.test(trimmed)) {
      section = 'resources';
      continue;
    }
    if (/^verbs:\s*$/.test(trimmed)) {
      section = 'verbs';
      continue;
    }
    if (/^[a-zA-Z0-9_-]+:\s*/.test(trimmed)) {
      current = null;
      section = null;
      continue;
    }
    const item = trimmed.match(/^-\s+(?:"([^"]*)"|'([^']*)'|([^\s#]+))/);
    if (item && section) {
      const value = item[1] ?? item[2] ?? item[3] ?? '';
      current[section].push(value);
    }
  }
  return rules;
}

const EXPECTED_MINIMAL_RBAC = new Map([
  ['agistack.io|agistackclusters', ['get', 'list', 'watch']],
  ['agistack.io|agistackrestores', ['get', 'list', 'watch']],
  ['agistack.io|agistackbackups', ['create', 'delete', 'get', 'list', 'patch', 'watch']],
  ['agistack.io|agistackclusters/status', ['get', 'patch', 'update']],
  ['agistack.io|agistackbackups/status', ['get', 'patch', 'update']],
  ['agistack.io|agistackrestores/status', ['get', 'patch', 'update']],
  ['agistack.io|agistackclusters/finalizers', ['update']],
  ['agistack.io|agistackbackups/finalizers', ['update']],
  ['agistack.io|agistackrestores/finalizers', ['update']],
  ['apps|deployments', ['create', 'get', 'list', 'patch', 'watch']],
  ['|services', ['create', 'get', 'list', 'patch', 'watch']],
  ['|pods', ['list']],
  ['|secrets', ['get']],
  ['events.k8s.io|events', ['create', 'patch']],
  ['batch|jobs', ['create', 'get', 'list', 'watch']],
  ['networking.k8s.io|ingresses', ['create', 'delete', 'get', 'list', 'patch', 'watch']],
  ['networking.k8s.io|networkpolicies', ['create', 'delete', 'get', 'list', 'patch', 'watch']],
  ['autoscaling|horizontalpodautoscalers', ['create', 'delete', 'get', 'list', 'patch', 'watch']],
  ['policy|poddisruptionbudgets', ['create', 'delete', 'get', 'list', 'patch', 'watch']],
  ['monitoring.coreos.com|servicemonitors', ['create', 'delete', 'get', 'patch']],
  ['coordination.k8s.io|leases', ['create', 'get', 'update']],
]);

function checkRbacRules(rel, content, failures) {
  if (/^\s*-\s*['"]?\*['"]?\s*$/m.test(content)) {
    failures.push(`${rel}: RBAC must not grant wildcard '*' resources or verbs`);
  }
  const rules = parseRbacRules(content);
  const actual = new Map();
  for (const rule of rules) {
    for (const group of rule.apiGroups) {
      for (const resource of rule.resources) {
        const key = `${group}|${resource}`;
        if (!actual.has(key)) actual.set(key, new Set());
        for (const verb of rule.verbs) actual.get(key).add(verb);
      }
    }
  }
  if (actual.has('|events')) {
    failures.push(`${rel}: unused core ""/events RBAC rule must be removed (use events.k8s.io/events)`);
  }
  for (const [key, expectedVerbs] of EXPECTED_MINIMAL_RBAC.entries()) {
    const foundSet = actual.get(key);
    const label = key.replace('|', '/') || key;
    if (!foundSet) {
      failures.push(`${rel}: missing required minimal RBAC rule for '${label}'`);
      continue;
    }
    const found = [...foundSet].sort();
    if (JSON.stringify(found) !== JSON.stringify(expectedVerbs)) {
      failures.push(
        `${rel}: RBAC for '${label}' must grant strictly [${expectedVerbs.join(', ')}], found [${found.join(', ')}]`,
      );
    }
  }
  for (const key of actual.keys()) {
    if (!EXPECTED_MINIMAL_RBAC.has(key) && key !== '|events') {
      failures.push(`${rel}: unexpected extra RBAC resource '${key.replace('|', '/')}'`);
    }
  }
}

function checkTemplates(repoRoot, failures) {
  const tplDir = path.join(repoRoot, CHART_REL, 'templates');
  if (!existsSync(tplDir)) {
    failures.push(`${CHART_REL}/templates: directory is missing`);
    return;
  }

  for (const required of REQUIRED_TEMPLATES) {
    if (!existsSync(path.join(tplDir, required))) {
      failures.push(`${CHART_REL}/templates/${required}: required template is missing`);
    }
  }

  const files = readdirSync(tplDir).sort();
  for (const file of files) {
    const rel = `${CHART_REL}/templates/${file}`;
    const raw = readFileSync(path.join(tplDir, file), 'utf8');
    checkBalancedGoTemplates(rel, raw, failures);
    if (FORBIDDEN_SECRET_ARG_RE.test(raw)) {
      failures.push(`${rel}: forbidden secret flag or secret literal detected in template`);
    }
    for (const doc of splitYamlDocuments(raw)) {
      checkNoIngressMetricsLeak(rel, doc, failures);
    }
  }

  const deployRel = `${CHART_REL}/templates/deployment.yaml`;
  const deployRaw = readText(repoRoot, deployRel, failures);
  if (deployRaw !== null) {
    const requiredSnippets = [
      ['"run"', 'operator run subcommand'],
      ['--metrics-bind=', '--metrics-bind CLI flag'],
      ['--leader-election=', '--leader-election CLI flag'],
      ['--lease-name=', '--lease-name CLI flag'],
      ['--lease-namespace=', '--lease-namespace CLI flag'],
      ['--watch-namespace=', '--watch-namespace CLI flag'],
      ['--default-backup-tools-image=', '--default-backup-tools-image CLI flag'],
      ['POD_NAME', 'Downward API POD_NAME env var'],
      ['POD_NAMESPACE', 'Downward API POD_NAMESPACE env var'],
      ['path: /healthz', 'liveness probe /healthz'],
      ['path: /readyz', 'readiness probe /readyz'],
      ['.Values.podSecurityContext', 'podSecurityContext reference'],
      ['.Values.securityContext', 'container securityContext reference'],
    ];
    for (const [needle, label] of requiredSnippets) {
      if (!deployRaw.includes(needle)) {
        failures.push(`${deployRel}: missing ${label} (${needle})`);
      }
    }
  }

  const rbacRel = `${CHART_REL}/templates/rbac.yaml`;
  const rbacRaw = readText(repoRoot, rbacRel, failures);
  if (rbacRaw !== null) {
    for (const needle of [
      'kind: ClusterRole',
      'kind: ClusterRoleBinding',
      'kind: Role',
      'kind: RoleBinding',
      'coordination.k8s.io',
      'leases',
      '.Values.watchNamespace',
      '.Values.leaderElection.enabled',
    ]) {
      if (!rbacRaw.includes(needle)) {
        failures.push(`${rbacRel}: missing '${needle}'`);
      }
    }
  }

  const helpersRel = `${CHART_REL}/templates/_helpers.tpl`;
  const helpersRaw = readText(repoRoot, helpersRel, failures);
  if (helpersRaw !== null && rbacRaw !== null) {
    checkRbacRules(`${helpersRel} + ${rbacRel}`, `${helpersRaw}\n${rbacRaw}`, failures);
  }
}

const AGISTACK_CRD_KINDS = new Set(['AgiStackCluster', 'AgiStackBackup', 'AgiStackRestore']);

function checkExamples(repoRoot, failures) {
  const examplesDir = path.join(repoRoot, EXAMPLES_REL);
  if (!existsSync(examplesDir)) {
    failures.push(`${EXAMPLES_REL}: directory is missing`);
    return;
  }

  for (const required of REQUIRED_EXAMPLES) {
    if (!existsSync(path.join(examplesDir, required))) {
      failures.push(`${EXAMPLES_REL}/${required}: required example manifest is missing`);
    }
  }

  const files = readdirSync(examplesDir).filter((f) => /\.(ya?ml)$/.test(f)).sort();
  for (const file of files) {
    const rel = `${EXAMPLES_REL}/${file}`;
    const raw = readFileSync(path.join(examplesDir, file), 'utf8');
    if (FORBIDDEN_SECRET_ARG_RE.test(raw)) {
      failures.push(`${rel}: forbidden secret CLI argument detected`);
    }
    const docs = splitYamlDocuments(raw);
    if (docs.length === 0) {
      failures.push(`${rel}: contains no YAML documents`);
      continue;
    }

    docs.forEach((doc, idx) => {
      const label = `${rel}#${idx + 1}`;
      const apiVersion = doc.match(/^apiVersion:\s*([^\s#]+)/m)?.[1];
      const kind = doc.match(/^kind:\s*([^\s#]+)/m)?.[1];
      if (!apiVersion) failures.push(`${label}: missing apiVersion`);
      if (!kind) failures.push(`${label}: missing kind`);
      if (!/^metadata:\s*\n(?:[ \t]+.*\n)*?[ \t]+name:\s*\S+/m.test(doc)) {
        failures.push(`${label}: missing metadata.name`);
      }
      checkNoIngressMetricsLeak(label, doc, failures);

      const isAgiStackKind = kind ? AGISTACK_CRD_KINDS.has(kind) : false;
      const isAgiStackGroup = typeof apiVersion === 'string' && apiVersion.startsWith('agistack.io/');
      if (isAgiStackKind || isAgiStackGroup) {
        if (apiVersion !== 'agistack.io/v1alpha1') {
          failures.push(
            `${label}: invalid apiVersion '${apiVersion ?? '<missing>'}' for kind '${kind ?? '<missing>'}' (expected 'agistack.io/v1alpha1')`,
          );
        } else if (kind === 'AgiStackCluster') {
          for (const field of ['image:', 'auth:', 'secretKeyRef:', 'vaultMasterKeyRef:', 'storage:', 'postgres:', 'urlSecretRef:', 's3:', 'bucket:', 'credentialsSecretRef:']) {
            if (!doc.includes(field)) {
              failures.push(`${label}: AgiStackCluster missing required field '${field.slice(0, -1)}'`);
            }
          }
          const bootstrapBlock = doc.match(/^[ \t]+bootstrapAdmin:\s*\n((?:[ \t]+.*\n?)*)/m)?.[1];
          if (bootstrapBlock) {
            const roleMatch = bootstrapBlock.match(/^[ \t]+role:\s*['"]?([^\s'"#]+)['"]?/m);
            if (roleMatch && roleMatch[1].toLowerCase() !== 'superadmin') {
              failures.push(
                `${label}: bootstrapAdmin.role must be 'superadmin' (or omitted to use host default), got '${roleMatch[1]}'`,
              );
            }
          }
        } else if (kind === 'AgiStackBackup') {
          if (!/\bclusterRef:\s*\S+/.test(doc)) {
            failures.push(`${label}: AgiStackBackup missing required spec.clusterRef`);
          }
        } else if (kind === 'AgiStackRestore') {
          if (!/\bclusterRef:\s*\S+/.test(doc)) {
            failures.push(`${label}: AgiStackRestore missing required spec.clusterRef`);
          }
          if (!/\bbackupRef:\s*\S+/.test(doc) && !/\bexternalSource:\s*/.test(doc)) {
            failures.push(`${label}: AgiStackRestore must specify backupRef or externalSource`);
          }
        } else {
          failures.push(`${label}: unexpected agistack.io/v1alpha1 kind '${kind}'`);
        }
      }
    });
  }

  const devSvcRel = `${EXAMPLES_REL}/dev-backing-services.yaml`;
  if (existsSync(path.join(repoRoot, devSvcRel))) {
    const devRaw = readFileSync(path.join(repoRoot, devSvcRel), 'utf8');
    if (!/NOT FOR PRODUCTION/i.test(devRaw)) {
      failures.push(`${devSvcRel}: must clearly mark resources as development-only / NOT FOR PRODUCTION`);
    }
    for (const secretName of ['agistack-dev-auth', 'agistack-dev-postgres', 'agistack-dev-s3']) {
      if (!devRaw.includes(`name: ${secretName}`)) {
        failures.push(`${devSvcRel}: missing expected dev Secret '${secretName}'`);
      }
    }
    const devActive = stripYamlComments(devRaw);
    if (/\bimage:\s*['"]?(?:docker\.io\/)?minio\/mc(?::|@|['"]|\s|$)/m.test(devActive)) {
      failures.push(
        `${devSvcRel}: must not reference pull-denied 'minio/mc' image; reuse the MinIO server image bundled mc binary`,
      );
    }
    const minioImages = [...devActive.matchAll(/^[ \t]*image:\s*['"]?([^\s'"]+)['"]?/gm)]
      .map((m) => m[1])
      .filter((img) => img.includes('minio'));
    if (minioImages.length < 2 || new Set(minioImages).size !== 1) {
      failures.push(
        `${devSvcRel}: expected MinIO Deployment and bucket-init Job to share the same MinIO image (found: ${minioImages.join(', ') || 'none'})`,
      );
    }
  }
}

function checkZeroEmojisInK8sDirs(repoRoot, failures) {
  const scan = (dir) => {
    if (!existsSync(dir)) return;
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const full = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        scan(full);
      } else {
        const content = readFileSync(full, 'utf8');
        EMOJI_RE.lastIndex = 0;
        const m = EMOJI_RE.exec(content);
        if (m) {
          const rel = path.relative(repoRoot, full).split(path.sep).join('/');
          const cp = m[0].codePointAt(0).toString(16).toUpperCase();
          failures.push(`${rel}: literal emoji U+${cp} is forbidden`);
        }
      }
    }
  };
  scan(path.join(repoRoot, CHART_REL));
  scan(path.join(repoRoot, EXAMPLES_REL));
}

function defaultExecHelm(args, cwd) {
  const res = spawnSync('helm', args, { cwd, encoding: 'utf8' });
  if (res.error) {
    return { status: -1, stdout: '', stderr: res.error.message };
  }
  return { status: res.status ?? 1, stdout: res.stdout ?? '', stderr: res.stderr ?? '' };
}

function checkHelmMatrix(repoRoot, options, failures) {
  if (options.runHelm === false) return false;
  const execHelm = options.execHelm ?? defaultExecHelm;
  const probe = execHelm(['version', '--short'], repoRoot);
  if (probe.status !== 0) {
    if (options.requireHelm) {
      failures.push(`helm CLI is required but unavailable: ${probe.stderr || 'not found on PATH'}`);
    }
    return false;
  }

  const chartDir = path.join(repoRoot, CHART_REL);
  const lint = execHelm(['lint', '--strict', chartDir], repoRoot);
  if (lint.status !== 0) {
    failures.push(`helm lint --strict failed:\n${lint.stdout}\n${lint.stderr}`.trim());
  }

  const defaultRender = execHelm(
    ['template', 'test-op', chartDir, '--namespace', 'agistack-system'],
    repoRoot,
  );
  if (defaultRender.status !== 0) {
    failures.push(`helm template (default) failed: ${defaultRender.stderr}`);
  } else {
    const out = defaultRender.stdout;
    for (const needle of ['kind: ClusterRole', 'kind: ClusterRoleBinding', 'leases', 'runAsNonRoot: true', 'allowPrivilegeEscalation: false', '/healthz', '/readyz']) {
      if (!out.includes(needle)) {
        failures.push(`helm template (default): missing '${needle}'`);
      }
    }
    for (const doc of splitYamlDocuments(out)) {
      checkNoIngressMetricsLeak('helm-template(default)', doc, failures);
    }
  }

  const nsRender = execHelm(
    ['template', 'test-op', chartDir, '--namespace', 'agistack-system', '--set', 'watchNamespace=tenant-a'],
    repoRoot,
  );
  if (nsRender.status !== 0) {
    failures.push(`helm template (watchNamespace) failed: ${nsRender.stderr}`);
  } else {
    const out = nsRender.stdout;
    if (out.includes('kind: ClusterRole') || out.includes('kind: ClusterRoleBinding')) {
      failures.push('helm template (watchNamespace): must not emit ClusterRole/ClusterRoleBinding');
    }
    if (!out.includes('namespace: tenant-a') || !out.includes('--watch-namespace=tenant-a')) {
      failures.push('helm template (watchNamespace): missing tenant-a Role/RoleBinding or --watch-namespace flag');
    }
  }

  const haRender = execHelm(
    [
      'template',
      'test-op',
      chartDir,
      '--namespace',
      'agistack-system',
      '--set',
      'replicaCount=2',
      '--set',
      'pdb.enabled=true',
      '--set',
      'serviceMonitor.enabled=true',
    ],
    repoRoot,
  );
  if (haRender.status !== 0) {
    failures.push(`helm template (HA+PDB+ServiceMonitor) failed: ${haRender.stderr}`);
  } else {
    const out = haRender.stdout;
    for (const needle of ['kind: PodDisruptionBudget', 'kind: ServiceMonitor', 'replicas: 2']) {
      if (!out.includes(needle)) {
        failures.push(`helm template (HA+PDB+ServiceMonitor): missing '${needle}'`);
      }
    }
  }
  return true;
}

export function checkK8sChart(repoRoot, options = {}) {
  const failures = [];
  checkChartYaml(repoRoot, failures);
  checkValuesAndSchema(repoRoot, failures);
  checkCrds(repoRoot, failures);
  checkTemplates(repoRoot, failures);
  checkExamples(repoRoot, failures);
  checkDockerfilesWorkspaceMembers(repoRoot, failures);
  checkZeroEmojisInK8sDirs(repoRoot, failures);
  const helmExecuted = checkHelmMatrix(repoRoot, options, failures);

  return {
    ok: failures.length === 0,
    helmExecuted,
    failures,
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const repoRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
  const requireHelm = process.argv.includes('--require-helm');
  const result = checkK8sChart(repoRoot, { requireHelm });
  if (!result.ok) {
    console.error(`Kubernetes chart validation FAILED (${result.failures.length} violation(s)):`);
    for (const failure of result.failures) {
      console.error(`  - ${failure}`);
    }
    process.exit(1);
  }
  const helmNote = result.helmExecuted
    ? 'helm lint + 3-profile template matrix verified'
    : 'helm binary not found on PATH (static checks passed)';
  console.log(`Kubernetes chart validation PASSED (${helmNote}).`);
}
