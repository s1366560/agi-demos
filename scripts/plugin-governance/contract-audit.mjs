// Canonical authorization contract fingerprinting (byte-identical to Rust
// `crates/runtime/src/host_capabilities.rs::authorization_contract_fingerprint`),
// manifest schema/runtime feature extraction, and undeclared compatibility auditing.
import { createHash } from 'node:crypto';
import { trySatisfiesRange, validateSemverRange } from './semver.mjs';
import {
  DEFAULT_DESKTOP_020_BASELINE,
  baselineSupportsRequirements,
  compareSchemaVersions,
  deriveMinVersionsForPolicy,
  evaluateContractContinuity,
  normalizeContractMap,
  resolvePolicyPackageOverrides,
} from './contract-continuity.mjs';

export {
  baselineSupportsRequirements,
  deriveMinVersionsForPolicy,
  resolvePolicyPackageOverrides,
};

const HOST_SERVICE_GRANT_PREFIX = 'event:request:host.service.';
const BASELINE_020_RUNTIME_KINDS = new Set(['native_module', 'wasm_js', 'wasm_module', 'mcp', 'declarative']);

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
  const declaredCapabilities = Array.isArray(manifest?.compatibility?.required_capabilities)
    ? [...new Set(
      manifest.compatibility.required_capabilities
        .filter((c) => typeof c === 'string' && c.trim())
        .map((c) => c.trim()),
    )].sort(cmpCodepoint)
    : [];
  const implicitCapabilitiesSet = new Set();
  const runtimeKind = manifest?.runtime?.kind ?? 'declarative';
  const runtimeExecution = manifest?.runtime?.execution ?? null;
  const runtimeActivation = manifest?.runtime?.activation ?? null;
  // Mirror crates/plugin-abi::PluginRuntime::is_process() and derive implicit
  // runtime-feature capabilities for any execution/activation/kind beyond 0.2.0.
  if (runtimeExecution === 'process' && runtimeActivation === 'on_request') {
    implicitCapabilitiesSet.add('execution:process');
  } else if (typeof runtimeExecution === 'string' && runtimeExecution.trim()) {
    implicitCapabilitiesSet.add(`execution:${runtimeExecution.trim()}`);
  }
  if (typeof runtimeActivation === 'string' && runtimeActivation.trim() && runtimeActivation.trim() !== 'on_request') {
    implicitCapabilitiesSet.add(`activation:${runtimeActivation.trim()}`);
  }
  if (typeof runtimeKind === 'string' && runtimeKind.trim() && !BASELINE_020_RUNTIME_KINDS.has(runtimeKind.trim())) {
    implicitCapabilitiesSet.add(`runtime_kind:${runtimeKind.trim()}`);
  }
  const implicitCapabilities = [...implicitCapabilitiesSet].sort(cmpCodepoint);
  const requiredCapabilities = [...new Set([...declaredCapabilities, ...implicitCapabilities])].sort(cmpCodepoint);
  const serviceNames = extractRequestedHostServices(manifest);
  const contractFingerprint = computeAuthorizationContractFingerprint(manifest);
  const serviceFingerprints = Object.fromEntries(serviceNames.map((svc) => [svc, contractFingerprint]));
  return {
    serviceNames,
    contractFingerprint,
    serviceFingerprints,
    serviceContracts,
    profiles,
    declaredCapabilities,
    implicitCapabilities,
    requiredCapabilities,
    hostApi: typeof manifest?.compatibility?.host_api === 'string' ? manifest.compatibility.host_api : null,
    schemaVersion: String(manifest?.schema_version ?? '2.1'),
    runtimeExecution,
    runtimeActivation,
  };
}

function makeBlockedAudit(code, message, summary, extras = {}) {
  return {
    blocked: true,
    code,
    message,
    contractChanged: true,
    requiresClientFirst: true,
    fingerprint: summary.contractFingerprint,
    serviceFingerprints: summary.serviceFingerprints,
    requiredContracts: extras.requiredContracts ?? summary.serviceContracts,
    requiredCapabilities: extras.requiredCapabilities ?? summary.requiredCapabilities,
    hostApi: summary.hostApi,
    schemaVersion: summary.schemaVersion,
    minHostVersion: extras.minHostVersion ?? null,
    minClientVersion: extras.minClientVersion ?? null,
    verifiedBaselines: extras.verifiedBaselines ?? [],
  };
}

export function auditPluginContractChange({
  manifest,
  baselinePackage = null,
  hostCompatibilityPolicy = null,
  targetVersion = null,
}) {
  const summary = extractManifestContractSummary(manifest);
  const candidateVersion = typeof targetVersion === 'string' && targetVersion.trim()
    ? targetVersion.trim()
    : (typeof manifest?.version === 'string' ? manifest.version.trim() : null);

  // 1) Fail-closed SemVer range validation for host_api and service_contracts.
  if (summary.hostApi !== null) {
    try {
      validateSemverRange(summary.hostApi);
    } catch (err) {
      return makeBlockedAudit(
        'BLOCK_INVALID_SEMVER_RANGE',
        `${manifest.id} declares invalid compatibility.host_api range '${summary.hostApi}': ${err instanceof Error ? err.message : String(err)}`,
        summary,
      );
    }
  }
  for (const [svc, range] of Object.entries(summary.serviceContracts)) {
    try {
      validateSemverRange(range);
    } catch (err) {
      return makeBlockedAudit(
        'BLOCK_INVALID_SEMVER_RANGE',
        `${manifest.id} declares invalid compatibility.service_contracts.${svc} range '${range}': ${err instanceof Error ? err.message : String(err)}`,
        summary,
      );
    }
  }

  const knownBaselines = Array.isArray(hostCompatibilityPolicy?.host_releases) && hostCompatibilityPolicy.host_releases.length > 0
    ? hostCompatibilityPolicy.host_releases
    : [DEFAULT_DESKTOP_020_BASELINE];
  const knownBaselineById = new Map(knownBaselines.filter((r) => r?.id).map((r) => [r.id, r]));
  const knownBaselineIds = new Set(knownBaselineById.keys());

  // 1b) Merge applicable policy package_overrides (`<id>@*` + `<id>@<candidateVersion>`).
  const candidateEffective = resolvePolicyPackageOverrides({
    pluginId: manifest.id,
    version: candidateVersion,
    policy: hostCompatibilityPolicy,
    baseServiceContracts: summary.serviceContracts,
    baseCapabilities: summary.requiredCapabilities,
    knownBaselineIds,
  });
  if (candidateEffective.error) {
    return makeBlockedAudit(candidateEffective.error.code, candidateEffective.error.message, summary);
  }
  const effectiveContracts = candidateEffective.serviceContracts;
  const effectiveCapabilities = candidateEffective.requiredCapabilities;

  // Validate every verified_baselines entry is consistent with candidate's effective constraints.
  for (const baselineId of candidateEffective.verifiedBaselines) {
    const rel = knownBaselineById.get(baselineId);
    if (!rel || !baselineSupportsRequirements(rel, {
      hostApi: summary.hostApi,
      schemaVersion: summary.schemaVersion,
      requiredCapabilities: effectiveCapabilities,
      serviceContracts: effectiveContracts,
      minHostVersion: candidateEffective.minHostVersion,
      minClientVersion: candidateEffective.minClientVersion,
    })) {
      return makeBlockedAudit(
        'BLOCK_INCONSISTENT_VERIFIED_BASELINE',
        `${manifest.id}@${candidateVersion ?? manifest.version} lists verified_baselines '${baselineId}' which contradicts its own effective compatibility constraints`,
        summary,
        {
          requiredContracts: effectiveContracts,
          requiredCapabilities: effectiveCapabilities,
          minHostVersion: candidateEffective.minHostVersion,
          minClientVersion: candidateEffective.minClientVersion,
          verifiedBaselines: candidateEffective.verifiedBaselines,
        },
      );
    }
  }

  // Normalize historical published baseline (backfilling from baseline version's policy override if partial).
  const baselineVersion = baselinePackage?.version ?? baselinePackage?.validated_version ?? null;
  const baselineFromPolicy = baselinePackage && hostCompatibilityPolicy
    ? resolvePolicyPackageOverrides({
      pluginId: manifest.id,
      version: baselineVersion,
      policy: hostCompatibilityPolicy,
      baseServiceContracts: baselinePackage.service_contracts ?? {},
      baseCapabilities: baselinePackage.required_capabilities ?? [],
    })
    : null;
  const prevFingerprint = typeof baselinePackage?.contract_fingerprint === 'string'
    ? baselinePackage.contract_fingerprint
    : null;
  const prevContracts = normalizeContractMap(
    baselineFromPolicy && !baselineFromPolicy.error
      ? baselineFromPolicy.serviceContracts
      : baselinePackage?.service_contracts,
  );
  const prevHostApi = typeof baselinePackage?.host_api === 'string' ? baselinePackage.host_api : null;
  const prevSchemaVersion = typeof baselinePackage?.schema_version === 'string'
    ? baselinePackage.schema_version
    : null;
  const prevCapabilities = new Set(
    baselineFromPolicy && !baselineFromPolicy.error
      ? baselineFromPolicy.requiredCapabilities
      : (Array.isArray(baselinePackage?.required_capabilities) ? baselinePackage.required_capabilities : []),
  );
  if (baselinePackage?.runtime_execution === 'process') {
    prevCapabilities.add('execution:process');
  }
  if (typeof baselinePackage?.runtime_activation === 'string' && baselinePackage.runtime_activation !== 'on_request') {
    prevCapabilities.add(`activation:${baselinePackage.runtime_activation}`);
  }
  const prevMinHostVersion = (typeof baselinePackage?.min_host_version === 'string' && baselinePackage.min_host_version.trim())
    ? baselinePackage.min_host_version.trim()
    : (baselineFromPolicy && !baselineFromPolicy.error ? baselineFromPolicy.minHostVersion : null);
  const prevMinClientVersion = (typeof baselinePackage?.min_client_version === 'string' && baselinePackage.min_client_version.trim())
    ? baselinePackage.min_client_version.trim()
    : (baselineFromPolicy && !baselineFromPolicy.error ? baselineFromPolicy.minClientVersion : null);

  const fingerprintChanged = Boolean(prevFingerprint && prevFingerprint !== summary.contractFingerprint);
  const boundServices = [...new Set([
    ...summary.serviceNames,
    ...Object.keys(prevContracts),
  ])].sort(cmpCodepoint);
  const isGuestServicePlugin = boundServices.length > 0;

  let serviceContractsBumped = false;
  for (const [svc, range] of Object.entries(effectiveContracts)) {
    if (prevContracts[svc] !== range) {
      serviceContractsBumped = true;
      break;
    }
  }

  const schemaUpgraded = Boolean(
    prevSchemaVersion && compareSchemaVersions(summary.schemaVersion, prevSchemaVersion) > 0,
  );
  const hostApiChanged = Boolean(summary.hostApi && prevHostApi !== summary.hostApi);
  const addedCapabilities = effectiveCapabilities.filter((cap) => !prevCapabilities.has(cap));

  // 2) Hard fail-closed gate: a guest service plugin that changed its authorization
  // contract fingerprint MUST declare/bump its compatibility.service_contracts range.
  if (isGuestServicePlugin && fingerprintChanged && !serviceContractsBumped) {
    const targetServices = boundServices.join(', ');
    return makeBlockedAudit(
      'BLOCK_UNDECLARED_CONTRACT_CHANGE',
      `${manifest.id} changed its authorization contract fingerprint (${prevFingerprint.slice(0, 19)} -> ${summary.contractFingerprint.slice(0, 19)}) without bumping compatibility.service_contracts for [${targetServices}]`,
      summary,
      { requiredContracts: effectiveContracts, requiredCapabilities: effectiveCapabilities },
    );
  }

  // 3) Hard fail-closed manifest schema/runtime feature gate (e.g. #276 on_tool).
  const declaredCapSet = new Set([
    ...summary.declaredCapabilities,
    ...effectiveCapabilities.filter((c) => !summary.implicitCapabilities.includes(c)),
  ]);
  for (const cap of summary.implicitCapabilities) {
    if (declaredCapSet.has(cap)) continue;
    const exposedBaseline = knownBaselines.find((rel) => {
      const apiMatches = !summary.hostApi
        || trySatisfiesRange(rel.host_api ?? '0.2.0', summary.hostApi).matched;
      if (!apiMatches) return false;
      const relCaps = new Set(Array.isArray(rel.capabilities) ? rel.capabilities : []);
      return !relCaps.has(cap);
    });
    if (exposedBaseline) {
      return makeBlockedAudit(
        'BLOCK_UNDECLARED_RUNTIME_FEATURE',
        `${manifest.id} uses runtime/manifest feature '${cap}' unsupported by ${exposedBaseline.id} (host_api ${exposedBaseline.host_api}) while still matching host_api '${summary.hostApi ?? '*'}' without declaring '${cap}' in compatibility.required_capabilities`,
        summary,
        { requiredContracts: effectiveContracts, requiredCapabilities: effectiveCapabilities },
      );
    }
  }

  // 4) Hard fail-closed continuity checks across service_contracts, host_api,
  //    baseline compatibility relaxation, and min_host_version / min_client_version.
  const continuity = evaluateContractContinuity({
    pluginId: manifest.id,
    candidateVersion,
    baselineVersion,
    summary,
    effectiveContracts,
    effectiveCapabilities,
    explicitMinHost: candidateEffective.minHostVersion,
    explicitMinClient: candidateEffective.minClientVersion,
    verifiedBaselines: candidateEffective.verifiedBaselines,
    prevContracts,
    prevHostApi,
    prevSchemaVersion,
    prevCapabilities,
    prevMinHostVersion,
    prevMinClientVersion,
    prevFingerprint,
    fingerprintChanged,
    knownBaselines,
    knownBaselineById,
    hasBaseline: Boolean(baselinePackage),
  });
  if (continuity.error) {
    return makeBlockedAudit(continuity.error.code, continuity.error.message, summary, {
      requiredContracts: effectiveContracts,
      requiredCapabilities: effectiveCapabilities,
      minHostVersion: continuity.effectiveMinHost,
      minClientVersion: continuity.effectiveMinClient,
      verifiedBaselines: candidateEffective.verifiedBaselines,
    });
  }

  const { effectiveMinHost, effectiveMinClient, channel } = continuity;
  const fullEffectiveReq = {
    hostApi: summary.hostApi,
    schemaVersion: summary.schemaVersion,
    requiredCapabilities: effectiveCapabilities,
    serviceContracts: effectiveContracts,
    minHostVersion: effectiveMinHost,
    minClientVersion: effectiveMinClient,
  };
  const supportedByAnyKnownBaseline = knownBaselines.some((rel) => (
    (channel === 'beta' || rel.channel === 'stable') && baselineSupportsRequirements(rel, fullEffectiveReq)
  ));
  const supportedByVerifiedBaseline = candidateEffective.verifiedBaselines.some((id) => {
    const rel = knownBaselineById.get(id);
    return Boolean(rel && (channel === 'beta' || rel.channel === 'stable') && baselineSupportsRequirements(rel, fullEffectiveReq));
  });

  const contractChanged = fingerprintChanged || serviceContractsBumped || schemaUpgraded || hostApiChanged || addedCapabilities.length > 0;
  const requiresClientFirst = (serviceContractsBumped && !supportedByVerifiedBaseline)
    || schemaUpgraded
    || hostApiChanged
    || addedCapabilities.length > 0
    || Boolean(candidateEffective.minHostVersion && !supportedByVerifiedBaseline)
    || Boolean(candidateEffective.minClientVersion && !supportedByVerifiedBaseline)
    || !supportedByAnyKnownBaseline
    || (!baselinePackage && (
      Object.keys(effectiveContracts).length > 0
      || effectiveCapabilities.length > 0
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
    serviceFingerprints: summary.serviceFingerprints,
    requiredContracts: effectiveContracts,
    requiredCapabilities: effectiveCapabilities,
    hostApi: summary.hostApi,
    schemaVersion: summary.schemaVersion,
    minHostVersion: effectiveMinHost,
    minClientVersion: effectiveMinClient,
    verifiedBaselines: candidateEffective.verifiedBaselines,
  };
}
