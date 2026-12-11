import fsp from 'node:fs/promises';
import http from 'node:http';
import path from 'node:path';
import { DatabaseSync } from 'node:sqlite';

export function computeSecretFingerprint(value) {
  const str = typeof value === 'string' ? value : '';
  let hash = 0x811c9dc5;
  for (let i = 0; i < str.length; i += 1) {
    hash ^= str.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash.toString(16).padStart(8, '0');
}

export async function createWasmPluginPackage(parentDir, opts = {}) {
  const id = opts.id || 'e2e-test-wasm';
  const name = opts.name || 'E2E Test WASM Plugin';
  const version = opts.version || '1.0.0';
  const pluginDir = path.join(parentDir, id);
  const uiDir = path.join(pluginDir, 'ui');
  await fsp.mkdir(uiDir, { recursive: true });

  const requiredPermissions = opts.permissionsRequired || [
    'event:intercept:tools.catalog',
    `event:handle:tools.invoke.${opts.toolName || 'e2e_echo'}`,
    'event:subscribe:e2e.ping',
    'route:register:/echo',
    ...(opts.includeStoragePerm === false ? [] : ['storage:kv:self']),
    'ui:view',
  ];

  const toolName = opts.toolName || 'e2e_echo';
  const manifest = {
    schema_version: '2.0',
    id,
    name,
    version,
    description: opts.description || 'Opaque-box E2E WASM JS plugin fixture',
    compatibility: {
      platforms: ['*'],
      ...(opts.hostApiRange ? { host_api: opts.hostApiRange } : {}),
    },
    runtime: {
      kind: 'wasm_js',
      entry: 'index.js',
      allowed_host_tools: [],
      limits: { max_fuel: 30_000_000, max_wall_ms: 5000 },
      tools: [
        {
          name: toolName,
          description: 'Echo message and configured prefix',
          read_only: true,
          input_schema: {
            type: 'object',
            properties: {
              msg: { type: 'string' },
            },
          },
        },
      ],
    },
    dependencies: opts.dependencies || [],
    provides: [`tool:${toolName}`],
    permissions: {
      required: requiredPermissions,
      declares: [
        {
          id: `${id}:use`,
          description: 'Invoke plugin echo route',
          default_roles: ['owner', 'admin', 'member'],
        },
      ],
    },
    events: {
      subscribes: [{ topic: 'e2e.ping', description: 'Receive ping events' }],
      handles: [{ topic: `tools.invoke.${toolName}`, description: 'Handle echo tool' }],
      intercepts: [{ topic: 'tools.catalog', priority: 50 }],
    },
    routes: [
      {
        method: 'POST',
        path: '/echo',
        auth: 'required',
        permission: `${id}:use`,
      },
      ...(opts.extraRoutes || []),
    ],
    settings: {
      scope: 'tenant',
      schema: {
        type: 'object',
        properties: {
          prefix: { type: 'string' },
          api_token: { type: 'string', format: 'password' },
        },
      },
      defaults: { prefix: 'hello', api_token: '' },
      secret_fields: ['api_token'],
      ui_schema: {
        api_token: { widget: 'password' },
      },
    },
    ui: {
      views: [
        {
          id: 'panel',
          title: `${name} Panel`,
          renderer: 'sandbox_iframe',
          entry: 'ui/index.html',
        },
      ],
    },
    assets: { ui_dir: 'ui' },
  };

  const entrySource = `function fnv1aHex(value) {
  var str = typeof value === 'string' ? value : '';
  var hash = 0x811c9dc5;
  for (var i = 0; i < str.length; i++) {
    hash ^= str.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  var hex = hash.toString(16);
  while (hex.length < 8) hex = '0' + hex;
  return hex;
}

async function handleTool(tool, args, config) {
  var cfg = config || {};
  var input = args || {};
  return {
    ok: true,
    plugin_id: ${JSON.stringify(id)},
    tool: tool,
    msg: input.msg || '',
    prefix: cfg.prefix || 'hello',
    secret_len: typeof cfg.api_token === 'string' ? cfg.api_token.length : 0,
    secret_hash: fnv1aHex(cfg.api_token || ''),
  };
}

async function handleRoute(req, config) {
  var cfg = config || {};
  var body = req && req.body ? req.body : {};
  if (body && body.op === 'storage_roundtrip') {
    if (typeof host === 'undefined' || !host.storage) {
      return { status: 500, body: { ok: false, error: 'host.storage unavailable' } };
    }
    var key = String(body.key || 'e2e_key');
    var val = String(body.value || 'e2e_val');
    await host.storage.set(key, val);
    var fetched = await host.storage.get(key);
    return { status: 200, body: { ok: true, key: key, value: fetched } };
  }
  var hasHeaders = Boolean(req && typeof req.headers === 'object' && req.headers !== null);
  var rawHeaders = hasHeaders ? req.headers : {};
  var headerKeys = Object.keys(rawHeaders).map(function (k) { return k.toLowerCase(); });
  var token = typeof cfg.api_token === 'string' ? cfg.api_token : '';
  var tokenFp = fnv1aHex(token);
  return {
    status: 200,
    body: {
      ok: true,
      plugin_id: ${JSON.stringify(id)},
      method: req ? req.method : '',
      path: req ? req.path : '',
      prefix: cfg.prefix || 'hello',
      has_secret: token.length > 0,
      secret_len: token.length,
      secret_fp: tokenFp,
      secret_hash: tokenFp,
      has_headers: hasHeaders,
      header_keys: headerKeys,
      req_serialized: JSON.stringify(req || {}),
      principal: req ? req.principal : null,
      echo: body,
    },
  };
}

async function handleEvent(envelope, config) {
  var cfg = config || {};
  return {
    received: true,
    topic: envelope ? envelope.topic : '',
    prefix: cfg.prefix || 'hello',
  };
}
`;

  const uiHtml = `<!doctype html>
<html lang="en">
<head><meta charset="utf-8"><title>${name}</title></head>
<body><main data-plugin="${id}"><h1>${name}</h1></main></body>
</html>
`;

  const manifestPath = path.join(pluginDir, 'agistack-plugin.json');
  const entryPath = path.join(pluginDir, 'index.js');
  const uiPath = path.join(uiDir, 'index.html');

  await fsp.writeFile(manifestPath, `${JSON.stringify(manifest, null, 2)}\n`, 'utf8');
  await fsp.writeFile(entryPath, entrySource, 'utf8');
  await fsp.writeFile(uiPath, uiHtml, 'utf8');

  return {
    id,
    toolName,
    dir: pluginDir,
    manifestPath,
    entryPath,
    uiPath,
    computeSecretFingerprint,
  };
}

export async function createBrokenJsWasmPluginPackage(parentDir, opts = {}) {
  const pkg = await createWasmPluginPackage(parentDir, {
    ...opts,
    id: opts.id || 'e2e-broken-js-wasm',
    name: opts.name || 'E2E Broken JS WASM Plugin',
  });
  const brokenSource = 'async function handleRoute(req, config { const === broken @@@;\n';
  await fsp.writeFile(pkg.entryPath, brokenSource, 'utf8');
  return pkg;
}

export function openSqliteReadOnly(dbPath) {
  return new DatabaseSync(dbPath, { readOnly: true });
}

export function createForeignSqliteDb(dbPath, appId = 0x12345678) {
  const db = new DatabaseSync(dbPath);
  try {
    db.exec(`PRAGMA application_id = ${appId};`);
    db.exec('CREATE TABLE foreign_records (id INTEGER PRIMARY KEY, note TEXT NOT NULL);');
    db.exec("INSERT INTO foreign_records (note) VALUES ('do-not-overwrite');");
  } finally {
    db.close();
  }
}

export async function startMockMarketServer({
  pluginId = 'demo-remote-wasm',
  version = '1.0.0',
  archiveBytes = Buffer.from('mock-tarball-payload'),
  sha256 = null,
} = {}) {
  const requests = [];
  const server = http.createServer((req, res) => {
    requests.push({ method: req.method, url: req.url });
    if (req.url === '/index.json') {
      const addr = server.address();
      const base = `http://127.0.0.1:${addr.port}`;
      res.writeHead(200, { 'Content-Type': 'application/json' });
      res.end(
        JSON.stringify({
          version: 1,
          packages: [
            {
              id: pluginId,
              name: `@e2e/${pluginId}`,
              version,
              description: 'Mock remote market plugin',
              author: 'e2e',
              category: 'extensions',
              kind: 'wasm_js',
              keywords: ['e2e'],
              engines: { agistack: '^0.1.0' },
              platforms: ['*'],
              versions: [
                {
                  version,
                  engines: { agistack: '^0.1.0' },
                  publishedAt: '2026-04-01T00:00:00Z',
                  downloadUrl: `${base}/pkg.tar.gz`,
                  ...(sha256 ? { sha256 } : {}),
                },
              ],
            },
          ],
        }),
      );
      return;
    }
    if (req.url === '/pkg.tar.gz') {
      res.writeHead(200, { 'Content-Type': 'application/gzip' });
      res.end(archiveBytes);
      return;
    }
    res.writeHead(404);
    res.end('not found');
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });

  const { port } = server.address();
  const baseUrl = `http://127.0.0.1:${port}`;
  return {
    port,
    baseUrl,
    indexUrl: `${baseUrl}/index.json`,
    archiveUrl: `${baseUrl}/pkg.tar.gz`,
    requests,
    close: () =>
      new Promise((resolve) => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      }),
  };
}

export async function startLoopbackCanaryServer() {
  const hits = [];
  const server = http.createServer((req, res) => {
    hits.push({ method: req.method, url: req.url, timestampMs: Date.now() });
    res.writeHead(200, { 'Content-Type': 'text/plain' });
    res.end('SSRF_CANARY_LEAKED');
  });

  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });

  const { port } = server.address();
  return {
    port,
    url: `http://127.0.0.1:${port}/canary`,
    hits,
    getHitCount: () => hits.length,
    close: () =>
      new Promise((resolve) => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      }),
  };
}
