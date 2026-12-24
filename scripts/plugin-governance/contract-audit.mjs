// Canonical authorization contract fingerprinting (byte-identical to Rust
// `crates/runtime/src/host_capabilities.rs::authorization_contract_fingerprint`)
// and undeclared service-contract change auditing for Client-First governance.
import { createHash } from 'node:crypto';

const HOST_SERVICE_GRANT_PREFIX = 'event:request:host.service.';

function isPlainObject(value) {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function cmpCodepoint(a, b) {
  return a < b ? -1 : a > b ? 1 : 0;
}

function collectSecretFieldsFromSchema(schema, prefix, out) {
  if (!isPlainObject(schema)) return;
  if (isPlainObject(schema.properties)) {
    for (const [name, propSchema] of Object.entries(schema.properties)) {
      const fieldPath = prefix ? `${prefix}.${name}` : name;
      if (isPlainObject(propSchema)) {
        const isPasswordFmt = typeof propSchema.format === 'string'
          && propSchema.format.toLowerCase() === 'password';
        const isSecretFlag = propSchema.secret === true;
        const isWriteOnly = propSchema.writeOnly === true;
        if (isPasswordFmt || isSecretFlag || isWriteOnly) {
          out.add(fieldPath);
        }
      }
      collectSecretFieldsFromSchema(propSchema, fieldPath, out);
    }
  }
  for (const combiner of ['allOf', 'anyOf', 'oneOf']) {
    if (Array.isArray(schema[combiner])) {
      for (const branch of schema[combiner]) {
        collectSecretFieldsFromSchema(branch, prefix, out);
      }
    }
  }
}

function collectSecretFieldsFromUiSchema(uiSchema, prefix, out) {
  if (!isPlainObject(uiSchema)) return;
  for (const [key, value] of Object.entries(uiSchema)) {
    if (key.startsWith('ui:') || key === 'widget') continue;
    if (!isPlainObject(value)) continue;
    const fieldPath = prefix ? `${prefix}.${key}` : key;
    const isPasswordWidget = (typeof value.widget === 'string' && value.widget.toLowerCase() === 'password')
      || (typeof value['ui:widget'] === 'string' && value['ui:widget'].toLowerCase() === 'password');
    if (isPasswordWidget) out.add(fieldPath);
    collectSecretFieldsFromUiSchema(value, fieldPath, out);
  }
}

function collectEffectiveSecretFields(settings) {
  const out = new Set();
  if (Array.isArray(settings?.secret_fields)) {
    for (const field of settings.secret_fields) {
      if (typeof field === 'string' && field.trim()) out.add(field.trim());
    }
  }
  if (settings?.schema) {
    collectSecretFieldsFromSchema(settings.schema, '', out);
  }
  if (settings?.ui_schema) {
    collectSecretFieldsFromUiSchema(settings.ui_schema, '', out);
  }
  return [...out].sort(cmpCodepoint);
}

export function canonicalJson(value) {
  if (value === null || typeof value === 'boolean' || typeof value === 'number' || typeof value === 'string') {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => canonicalJson(item === undefined ? null : item)).join(',')}]`;
  }
  if (isPlainObject(value)) {
    const keys = Object.keys(value)
      .filter((k) => value[k] !== undefined)
      .sort(cmpCodepoint);
    return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalJson(value[k])}`).join(',')}}`;
  }
  return 'null';
}

export function computeAuthorizationContractFingerprint(manifest) {
  const routes = (Array.isArray(manifest?.routes) ? manifest.routes : []).map((r) => ({
    auth: r.auth ?? 'required',
    method: r.method,
    path: r.path,
    permission: r.permission ?? null,
    request_schema: r.request_schema ?? null,
    response_mode: r.response_mode ?? 'unary',
    response_schema: r.response_schema ?? null,
  }));

  const optionalBackend = (Array.isArray(manifest?.permissions?.optional) ? manifest.permissions.optional : [])
    .filter((perm) => perm !== 'ui:notify');

  const declares = (Array.isArray(manifest?.permissions?.declares) ? manifest.permissions.declares : []).map((d) => ({
    default_roles: Array.isArray(d.default_roles) ? d.default_roles : ['owner', 'admin'],
    id: d.id,
  }));

  const publishes = (Array.isArray(manifest?.events?.publishes) ? manifest.events.publishes : []).map((e) => ({
    client_visible: e.client_visible === true,
    mode: e.mode ?? null,
    payload_schema: e.payload_schema ?? null,
    topic: e.topic,
  }));

  const subscribes = (Array.isArray(manifest?.events?.subscribes) ? manifest.events.subscribes : []).map((e) => ({
    topic: e.topic,
  }));

  const handles = (Array.isArray(manifest?.events?.handles) ? manifest.events.handles : []).map((e) => ({
    input_schema: e.input_schema ?? null,
    output_schema: e.output_schema ?? null,
    topic: e.topic,
  }));

  const intercepts = (Array.isArray(manifest?.events?.intercepts) ? manifest.events.intercepts : []).map((e) => ({
    priority: e.priority ?? 0,
    short_circuit: e.short_circuit === true,
    topic: e.topic,
  }));

  const tools = (Array.isArray(manifest?.runtime?.tools) ? manifest.runtime.tools : []).map((t) => ({
    elevated: t.elevated === true,
    input_schema: t.input_schema ?? { type: 'object', properties: {} },
    mutating: t.mutating === true,
    name: t.name,
    read_only: t.read_only === true,
  }));

  const dependencies = (Array.isArray(manifest?.dependencies) ? manifest.dependencies : []).map((d) => (
    typeof d === 'string'
      ? { optional: false, target: d, version_range: null }
      : {
        optional: d.optional === true,
        target: d.target ?? d.id ?? '',
        version_range: d.version_range ?? null,
      }
  ));

  const settings = manifest?.settings ?? {};
  const envelope = {
    allowed_host_tools: Array.isArray(manifest?.runtime?.allowed_host_tools) ? manifest.runtime.allowed_host_tools : [],
    dependencies,
    events: {
      handles,
      intercepts,
      metadata_only_topics: Array.isArray(manifest?.events?.metadata_only_topics)
        ? manifest.events.metadata_only_topics
        : [],
      publishes,
      subscribes,
    },
    fingerprint_version: 1,
    id: manifest?.id ?? '',
    mcp_servers: Array.isArray(manifest?.runtime?.mcp_servers) ? manifest.runtime.mcp_servers : [],
    multi_instance: manifest?.multi_instance === true,
    permissions: {
      declares,
      optional_backend: optionalBackend,
      required: Array.isArray(manifest?.permissions?.required) ? manifest.permissions.required : [],
    },
    provides: Array.isArray(manifest?.provides) ? manifest.provides : [],
    routes,
    runtime: {
      activation: manifest?.runtime?.activation ?? null,
      execution: manifest?.runtime?.execution ?? null,
      kind: manifest?.runtime?.kind ?? 'declarative',
      parallel: manifest?.runtime?.parallel === true,
    },
    settings: {
      patch_fields: Array.isArray(settings.patch_fields) ? settings.patch_fields : null,
      schema: settings.schema ?? null,
      scope: settings.scope ?? 'tenant',
      secret_fields: collectEffectiveSecretFields(settings),
    },
    tools,
  };

  const digest = createHash('sha256').update(canonicalJson(envelope), 'utf8').digest('hex');
  return `sha256:${digest}`;
}

export function extractRequestedHostServices(manifest) {
  const services = new Set();
  const required = Array.isArray(manifest?.permissions?.required) ? manifest.permissions.required : [];
  for (const grant of required) {
    if (typeof grant === 'string' && grant.startsWith(HOST_SERVICE_GRANT_PREFIX)) {
      const svc = grant.slice(HOST_SERVICE_GRANT_PREFIX.length).trim();
      if (svc && !svc.includes('*')) services.add(svc);
    }
  }
  return [...services].sort(cmpCodepoint);
}

export function extractManifestContractSummary(manifest) {
  const rawContracts = isPlainObject(manifest?.compatibility?.service_contracts)
    ? manifest.compatibility.service_contracts
    : {};
  const serviceContracts = {};
  for (const key of Object.keys(rawContracts).sort(cmpCodepoint)) {
    if (typeof rawContracts[key] === 'string' && rawContracts[key].trim()) {
      serviceContracts[key] = rawContracts[key].trim();
    }
  }
  const profiles = Array.isArray(manifest?.compatibility?.profiles)
    ? manifest.compatibility.profiles.filter((p) => typeof p === 'string' && p.trim())
    : [];
  const requiredCapabilitiesSet = new Set(
    Array.isArray(manifest?.compatibility?.required_capabilities)
      ? manifest.compatibility.required_capabilities
        .filter((c) => typeof c === 'string' && c.trim())
        .map((c) => c.trim())
      : [],
  );
  // Mirror crates/plugin-abi::PluginRuntime::is_process() and
  // crates/plugins/src/compat_resolver.rs::extract_version_contracts_from_manifest().
  if (manifest?.runtime?.execution === 'process' && manifest?.runtime?.activation === 'on_request') {
    requiredCapabilitiesSet.add('execution:process');
  }
  const requiredCapabilities = [...requiredCapabilitiesSet].sort(cmpCodepoint);
  return {
    serviceNames: extractRequestedHostServices(manifest),
    contractFingerprint: computeAuthorizationContractFingerprint(manifest),
    serviceContracts,
    profiles,
    requiredCapabilities,
    hostApi: typeof manifest?.compatibility?.host_api === 'string' ? manifest.compatibility.host_api : null,
    schemaVersion: String(manifest?.schema_version ?? '2.1'),
    runtimeExecution: manifest?.runtime?.execution ?? null,
  };
}

function normalizeContractMap(map) {
  if (!isPlainObject(map)) return {};
  const out = {};
  for (const key of Object.keys(map).sort(cmpCodepoint)) {
    if (typeof map[key] === 'string' && map[key].trim()) {
      out[key] = map[key].trim();
    }
  }
  return out;
}

function compareSchemaVersions(a, b) {
  const parse = (raw) => String(raw ?? '2.0').split('.').map((n) => Number.parseInt(n, 10) || 0);
  const pa = parse(a);
  const pb = parse(b);
  const len = Math.max(pa.length, pb.length);
  for (let i = 0; i < len; i += 1) {
    const x = pa[i] ?? 0;
    const y = pb[i] ?? 0;
    if (x !== y) return x < y ? -1 : 1;
  }
  return 0;
}

export function auditPluginContractChange({ manifest, baselinePackage = null }) {
  const summary = extractManifestContractSummary(manifest);
  const prevFingerprint = typeof baselinePackage?.contract_fingerprint === 'string'
    ? baselinePackage.contract_fingerprint
    : null;
  const prevContracts = normalizeContractMap(baselinePackage?.service_contracts);
  const declaredContracts = summary.serviceContracts;
  const prevHostApi = typeof baselinePackage?.host_api === 'string' ? baselinePackage.host_api : null;
  const prevSchemaVersion = typeof baselinePackage?.schema_version === 'string'
    ? baselinePackage.schema_version
    : null;
  const prevCapabilities = new Set(
    Array.isArray(baselinePackage?.required_capabilities) ? baselinePackage.required_capabilities : [],
  );
  if (baselinePackage?.runtime_execution === 'process') {
    prevCapabilities.add('execution:process');
  }

  const fingerprintChanged = Boolean(prevFingerprint && prevFingerprint !== summary.contractFingerprint);
  const boundServices = [...new Set([
    ...summary.serviceNames,
    ...Object.keys(prevContracts),
  ])].sort(cmpCodepoint);
  const isGuestServicePlugin = boundServices.length > 0;

  let serviceContractsBumped = false;
  for (const [svc, range] of Object.entries(declaredContracts)) {
    if (prevContracts[svc] !== range) {
      serviceContractsBumped = true;
      break;
    }
  }

  const schemaUpgraded = Boolean(
    prevSchemaVersion && compareSchemaVersions(summary.schemaVersion, prevSchemaVersion) > 0,
  );
  const hostApiChanged = Boolean(summary.hostApi && prevHostApi !== summary.hostApi);
  const addedCapabilities = summary.requiredCapabilities.filter((cap) => !prevCapabilities.has(cap));

  // Hard fail-closed gate: a guest service plugin that changed its authorization
  // contract fingerprint MUST declare/bump its compatibility.service_contracts range.
  if (isGuestServicePlugin && fingerprintChanged && !serviceContractsBumped) {
    const targetServices = boundServices.join(', ');
    return {
      blocked: true,
      code: 'BLOCK_UNDECLARED_CONTRACT_CHANGE',
      message: `${manifest.id} changed its authorization contract fingerprint (${prevFingerprint.slice(0, 19)} -> ${summary.contractFingerprint.slice(0, 19)}) without bumping compatibility.service_contracts for [${targetServices}]`,
      contractChanged: true,
      requiresClientFirst: true,
      fingerprint: summary.contractFingerprint,
      requiredContracts: declaredContracts,
      requiredCapabilities: summary.requiredCapabilities,
      hostApi: summary.hostApi,
      schemaVersion: summary.schemaVersion,
    };
  }

  const contractChanged = fingerprintChanged || serviceContractsBumped || schemaUpgraded || hostApiChanged || addedCapabilities.length > 0;
  const requiresClientFirst = serviceContractsBumped
    || schemaUpgraded
    || hostApiChanged
    || addedCapabilities.length > 0
    || (!baselinePackage && (
      Object.keys(declaredContracts).length > 0
      || summary.requiredCapabilities.length > 0
      || Boolean(summary.hostApi)
      || compareSchemaVersions(summary.schemaVersion, '2.0') > 0
    ));

  return {
    blocked: false,
    code: null,
    message: null,
    contractChanged,
    requiresClientFirst,
    fingerprint: summary.contractFingerprint,
    requiredContracts: declaredContracts,
    requiredCapabilities: summary.requiredCapabilities,
    hostApi: summary.hostApi,
    schemaVersion: summary.schemaVersion,
  };
}
