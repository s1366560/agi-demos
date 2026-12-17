import { spawn } from 'node:child_process';
import {
  DEFAULT_TIMEOUT_MS,
  HOST_BOOT_TIMEOUT_MS,
  assertBinaryExists,
  createEphemeralDirs,
  createRingBuffer,
  randomSecret,
  terminateChildProcess,
  waitUntil,
} from './env.mjs';

const AMBIENT_ENV_TO_SCRUB = [
  'AGISTACK_IPC_SECRET',
  'AGISTACK_LOCAL_MARKET_DIR',
  'SECRET_KEY',
  'AGISTACK_ALLOW_INSECURE_NO_AUTH',
  'AGISTACK_REQUIRE_AUTH',
  'AGISTACK_ALLOWED_WORKSPACE_ROOTS',
  'AGISTACK_BOOTSTRAP_ADMIN_EMAIL',
  'AGISTACK_BOOTSTRAP_ADMIN_PASSWORD',
  'LLM_PROVIDER',
  'LLM_MODEL',
  'LLM_BASE_URL',
  'OPENAI_API_KEY',
  'OPENAI_COMPATIBLE_API_KEY',
  'ANTHROPIC_API_KEY',
  'DATABASE_URL',
  'NEO4J_URI',
  'NEO4J_USER',
  'NEO4J_PASSWORD',
];

function buildHostSpawnSpec(opts = {}) {
  const binPath = assertBinaryExists('host');
  const profile = opts.profile || 'desktop';
  const bind = opts.bind !== undefined ? opts.bind : '127.0.0.1:0';
  const args = ['--profile', profile];
  if (opts.skipDefaultPlugins ?? !opts.extraArgs?.includes('--seed-plugins-dir')) {
    args.push('--skip-default-plugins');
  }

  if (bind) {
    args.push('--bind', bind);
  }
  if (opts.dataDir) {
    args.push('--data-dir', opts.dataDir);
  }
  if (opts.workspaceDir) {
    args.push('--workspace', opts.workspaceDir);
  }
  if (opts.disableExternalPlugins) {
    args.push('--disable-external-plugins');
  }
  if (Array.isArray(opts.extraArgs) && opts.extraArgs.length > 0) {
    args.push(...opts.extraArgs);
  }

  const env = { ...process.env };
  delete env.AGISTACK_SEED_PLUGINS_DIR;
  for (const key of AMBIENT_ENV_TO_SCRUB) {
    delete env[key];
  }
  env.AGISTACK_MODELS_DEV_OFFLINE = '1';
  env.RUST_LOG = opts.rustLog || 'agistack=info,warn';

  let effectiveIpcSecret = null;
  if (profile === 'desktop') {
    if (opts.ipcSecret === undefined) {
      effectiveIpcSecret = randomSecret(32);
    } else if (typeof opts.ipcSecret === 'string' && opts.ipcSecret.length > 0) {
      effectiveIpcSecret = opts.ipcSecret;
    }
    if (effectiveIpcSecret) {
      env.AGISTACK_IPC_SECRET = effectiveIpcSecret;
    }
  } else if (typeof opts.ipcSecret === 'string' && opts.ipcSecret.length > 0) {
    effectiveIpcSecret = opts.ipcSecret;
    env.AGISTACK_IPC_SECRET = effectiveIpcSecret;
  }

  if (profile === 'cloud') {
    if (opts.secretKey === undefined) {
      env.SECRET_KEY = randomSecret(32);
    } else if (typeof opts.secretKey === 'string') {
      env.SECRET_KEY = opts.secretKey;
    }
  } else if (typeof opts.secretKey === 'string') {
    env.SECRET_KEY = opts.secretKey;
  }

  if (opts.bootstrapAdminEmail !== undefined) {
    env.AGISTACK_BOOTSTRAP_ADMIN_EMAIL = opts.bootstrapAdminEmail;
  }
  if (opts.bootstrapAdminPassword !== undefined) {
    env.AGISTACK_BOOTSTRAP_ADMIN_PASSWORD = opts.bootstrapAdminPassword;
  }
  if (opts.allowedWorkspaceRoots) {
    env.AGISTACK_ALLOWED_WORKSPACE_ROOTS = Array.isArray(opts.allowedWorkspaceRoots)
      ? opts.allowedWorkspaceRoots.join(':')
      : String(opts.allowedWorkspaceRoots);
  }
  if (opts.env && typeof opts.env === 'object') {
    for (const [k, v] of Object.entries(opts.env)) {
      if (v === undefined || v === null) delete env[k];
      else env[k] = String(v);
    }
  }

  return { binPath, profile, args, env, effectiveIpcSecret };
}

function buildAuthHeaders(auth, defaultIpcSecret) {
  if (auth === 'none' || auth === null || auth === false) {
    return {};
  }
  if (auth === undefined || auth === 'default') {
    return defaultIpcSecret ? { 'X-AgiStack-IPC-Secret': defaultIpcSecret } : {};
  }
  if (typeof auth === 'string') {
    return { Authorization: `Bearer ${auth}` };
  }
  const out = {};
  if (auth.bearer) out.Authorization = `Bearer ${auth.bearer}`;
  if (auth.apiKey) out['X-API-Key'] = auth.apiKey;
  if (auth.ipcSecret) out['X-AgiStack-IPC-Secret'] = auth.ipcSecret;
  if (auth.headers) Object.assign(out, auth.headers);
  return out;
}

export async function startHost(opts = {}) {
  // Validate compiled binary before allocating any ephemeral /tmp directories.
  assertBinaryExists('host');

  let ownedDirs = null;
  let dataDir = opts.dataDir;
  let workspaceDir = opts.workspaceDir;
  let child = null;

  const bootTimeoutMs = opts.bootTimeoutMs || HOST_BOOT_TIMEOUT_MS;
  const stderrRing = createRingBuffer(200);
  const stdoutRing = createRingBuffer(200);
  let spec;
  let readyPayload;

  try {
    if (!dataDir || !workspaceDir) {
      ownedDirs = await createEphemeralDirs(`agistack-${opts.profile || 'desktop'}-`);
      dataDir = dataDir || ownedDirs.dataDir;
      workspaceDir = workspaceDir || ownedDirs.workspaceDir;
    }

    spec = buildHostSpawnSpec({ ...opts, dataDir, workspaceDir });

    child = spawn(spec.binPath, spec.args, {
      cwd: workspaceDir,
      env: spec.env,
      stdio: ['ignore', 'pipe', 'pipe'],
    });

    child.stderr.on('data', (chunk) => stderrRing.push(chunk));

    readyPayload = await new Promise((resolve, reject) => {
      let settled = false;
      let stdoutBuf = '';

      const fail = (err) => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        if (stdoutBuf.trim().length > 0) {
          stdoutRing.push(stdoutBuf);
          stdoutBuf = '';
        }
        reject(err);
      };

      const timer = setTimeout(() => {
        fail(
          new Error(
            `agistack-host (${spec.profile}) did not emit ready JSON within ${bootTimeoutMs}ms.\n` +
              `stdout:\n${stdoutRing.toString()}\nstderr:\n${stderrRing.toString()}`,
          ),
        );
      }, bootTimeoutMs);
      timer.unref?.();

      // Persistent data listener drains child.stdout both during boot and post-ready.
      child.stdout.on('data', (chunk) => {
        if (settled) {
          stdoutRing.push(chunk);
          return;
        }
        stdoutBuf += chunk.toString('utf8');
        let nlIdx;
        while ((nlIdx = stdoutBuf.indexOf('\n')) !== -1) {
          const line = stdoutBuf.slice(0, nlIdx);
          stdoutBuf = stdoutBuf.slice(nlIdx + 1);
          stdoutRing.push(line);
          if (!settled) {
            const trimmed = line.trim();
            if (trimmed.startsWith('{')) {
              try {
                const parsed = JSON.parse(trimmed);
                if (parsed && parsed.ready === true && parsed.url) {
                  settled = true;
                  clearTimeout(timer);
                  if (stdoutBuf.length > 0) {
                    stdoutRing.push(stdoutBuf);
                    stdoutBuf = '';
                  }
                  resolve(parsed);
                }
              } catch {
                // Ignore non-JSON stdout log line.
              }
            }
          }
        }
      });
      child.stdout.resume();

      child.once('error', (err) => fail(new Error(`Failed to spawn agistack-host: ${err.message}`)));
      child.once('exit', (code, signal) => {
        fail(
          new Error(
            `agistack-host (${spec.profile}) exited before ready (code=${code}, signal=${signal}).\n` +
              `stdout:\n${stdoutRing.toString()}\nstderr:\n${stderrRing.toString()}`,
          ),
        );
      });
    });
  } catch (err) {
    if (child) {
      await terminateChildProcess(child);
    }
    if (ownedDirs && !opts.keepDirsOnFailure) {
      await ownedDirs.cleanup();
    }
    throw err;
  }

  const baseUrl = String(readyPayload.url).replace(/\/+$/, '');
  const wsBaseUrl = baseUrl.replace(/^http/, 'ws');
  let stopped = false;

  async function request(method, urlPath, reqOpts = {}) {
    const querySuffix = reqOpts.query
      ? `?${new URLSearchParams(
          Object.entries(reqOpts.query).filter(([, v]) => v !== undefined && v !== null),
        ).toString()}`
      : '';
    const fullUrl = `${baseUrl}${urlPath}${querySuffix}`;
    const headers = {
      ...buildAuthHeaders(reqOpts.auth, spec.effectiveIpcSecret),
      ...(reqOpts.headers || {}),
    };

    let body = reqOpts.body;
    if (reqOpts.json !== undefined) {
      body = JSON.stringify(reqOpts.json);
      if (!headers['Content-Type'] && !headers['content-type']) {
        headers['Content-Type'] = 'application/json';
      }
    }

    const controller = new AbortController();
    const timeoutMs = reqOpts.timeoutMs || DEFAULT_TIMEOUT_MS;
    const timer = setTimeout(() => controller.abort(), timeoutMs);
    timer.unref?.();

    let res;
    let buf;
    try {
      res = await fetch(fullUrl, {
        method,
        headers,
        body,
        redirect: reqOpts.redirect || 'manual',
        signal: controller.signal,
      });
      buf = Buffer.from(await res.arrayBuffer());
    } finally {
      clearTimeout(timer);
    }
    const text = buf.toString('utf8');
    let parsedJson = null;
    if (text.length > 0) {
      try {
        parsedJson = JSON.parse(text);
      } catch {
        parsedJson = null;
      }
    }
    return {
      status: res.status,
      ok: res.ok,
      headers: res.headers,
      text,
      json: parsedJson,
      buffer: buf,
    };
  }

  async function json(method, urlPath, reqOpts = {}) {
    const res = await request(method, urlPath, reqOpts);
    if (!res.ok) {
      throw new Error(
        `HTTP ${method} ${urlPath} failed with ${res.status}: ${res.text.slice(0, 500)}\n` +
          `Host stderr tail:\n${stderrRing.lines().slice(-15).join('\n')}`,
      );
    }
    return res.json;
  }

  async function stop({ keepDirs = false } = {}) {
    if (stopped) return;
    stopped = true;
    await terminateChildProcess(child);
    if (ownedDirs && !keepDirs) {
      await ownedDirs.cleanup();
    }
  }

  return {
    child,
    profile: readyPayload.profile || spec.profile,
    port: readyPayload.port,
    url: baseUrl,
    wsUrl: wsBaseUrl,
    dataDir,
    workspaceDir,
    rootDir: ownedDirs?.rootDir || null,
    ipcSecret: spec.effectiveIpcSecret,
    getStderr: () => stderrRing.toString(),
    getStdout: () => stdoutRing.toString(),
    authHeaders: (auth) => buildAuthHeaders(auth, spec.effectiveIpcSecret),
    request,
    json,
    login: ({ email, password, tenant_id }) =>
      request('POST', '/api/v1/auth/login', {
        auth: 'none',
        json: tenant_id ? { email, password, tenant_id } : { email, password },
      }),
    createTenant: ({ id, name }, auth) =>
      json('POST', '/api/v1/tenants', { auth, json: { id, name } }),
    createUser: ({ email, display_name, password, tenant_id, role }, auth) =>
      json('POST', '/api/v1/users', {
        auth,
        json: { email, display_name, password, tenant_id, role },
      }),
    mintApiKey: ({ label, role }, auth) =>
      json('POST', '/api/v1/auth/api-keys', { auth, json: { label, role } }),
    issueWsTicket: (auth) =>
      json('POST', '/api/v1/ws/ticket', { auth, json: {} }),
    createSession: (payload = {}, auth) =>
      json('POST', '/api/v1/p/agistack.agent-runtime/sessions', { auth, json: payload }),
    configureMockLlm: (
      mockLlm,
      {
        provider_id = 'openai_compatible',
        model = 'mock-gpt-4',
        api_key = 'sk-mock-e2e',
        activate = true,
        auth,
      } = {},
    ) => {
      const base_url = provider_id === 'anthropic'
        ? mockLlm.anthropicBaseUrl
        : mockLlm.openaiBaseUrl;
      return json('POST', '/api/v1/p/agistack.llm-router/configure', {
        auth,
        json: { provider_id, base_url, model, api_key, activate },
      });
    },
    pollPluginTask: (taskId, { auth, timeoutMs = DEFAULT_TIMEOUT_MS } = {}) =>
      waitUntil(
        async () => {
          const task = await json('GET', `/api/v1/plugins/tasks/${taskId}`, { auth });
          if (['done', 'failed', 'cancelled'].includes(task.status)) {
            return task;
          }
          return null;
        },
        { timeoutMs, intervalMs: 50, label: `plugin task ${taskId}` },
      ),
    stop,
    cleanupDirs: async () => {
      if (ownedDirs) await ownedDirs.cleanup();
    },
  };
}

export async function startHostExpectFailure(opts = {}) {
  // Validate compiled binary before allocating any ephemeral /tmp directories.
  assertBinaryExists('host');

  let ownedDirs = null;
  let dataDir = opts.dataDir;
  let workspaceDir = opts.workspaceDir;
  let child = null;

  const timeoutMs = opts.bootTimeoutMs || 8000;
  let stdout = '';
  let stderr = '';

  try {
    if (!dataDir || !workspaceDir) {
      ownedDirs = await createEphemeralDirs('agistack-fail-');
      dataDir = dataDir || ownedDirs.dataDir;
      workspaceDir = workspaceDir || ownedDirs.workspaceDir;
    }

    const spec = buildHostSpawnSpec({ ...opts, dataDir, workspaceDir });

    child = spawn(spec.binPath, spec.args, {
      cwd: workspaceDir,
      env: spec.env,
      stdio: ['ignore', 'pipe', 'pipe'],
    });

    const result = await new Promise((resolve, reject) => {
      let settled = false;
      let timedOut = false;
      let stdoutLineBuf = '';

      const timer = setTimeout(() => {
        if (settled) return;
        timedOut = true;
        settled = true;
        reject(
          new Error(
            `Expected agistack-host (${spec.profile}) to fail fast, but it stayed alive for ${timeoutMs}ms.\n` +
              `stdout:\n${stdout}\nstderr:\n${stderr}`,
          ),
        );
      }, timeoutMs);
      timer.unref?.();

      child.stdout.on('data', (c) => {
        const chunkText = c.toString('utf8');
        stdout += chunkText;
        if (settled || timedOut) return;
        stdoutLineBuf += chunkText;
        let nlIdx;
        while ((nlIdx = stdoutLineBuf.indexOf('\n')) !== -1) {
          const line = stdoutLineBuf.slice(0, nlIdx).trim();
          stdoutLineBuf = stdoutLineBuf.slice(nlIdx + 1);
          if (!line.startsWith('{')) continue;
          try {
            const parsed = JSON.parse(line);
            if (parsed && parsed.ready === true) {
              settled = true;
              clearTimeout(timer);
              reject(
                new Error(
                  `Expected agistack-host (${spec.profile}) to fail fast, but it emitted ready JSON: ${line}\n` +
                    `stdout:\n${stdout}\nstderr:\n${stderr}`,
                ),
              );
              return;
            }
          } catch {
            // Ignore non-JSON stdout line.
          }
        }
      });

      child.stderr.on('data', (c) => {
        stderr += c.toString('utf8');
      });

      child.once('error', (err) => {
        if (settled || timedOut) return;
        settled = true;
        clearTimeout(timer);
        reject(err);
      });

      child.once('close', (exitCode, signal) => {
        if (settled || timedOut) return;
        settled = true;
        clearTimeout(timer);
        resolve({ exitCode, signal, stdout, stderr });
      });
    });

    if (
      result.signal !== null ||
      typeof result.exitCode !== 'number' ||
      result.exitCode === 0
    ) {
      throw new Error(
        `Expected clean non-zero exit code (signal=null) from agistack-host, got exitCode=${result.exitCode}, signal=${result.signal}.\n` +
          `stdout:\n${stdout}\nstderr:\n${stderr}`,
      );
    }
    return result;
  } finally {
    if (child) {
      await terminateChildProcess(child);
    }
    if (ownedDirs) {
      await ownedDirs.cleanup();
    }
  }
}
