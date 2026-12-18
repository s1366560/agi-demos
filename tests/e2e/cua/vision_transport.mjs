// Live, opt-in transport. Forward the host's original request body and the
// provider's SSE bytes unchanged. Never supply tool calls, answers or images.
import { randomBytes } from 'node:crypto';
import { once } from 'node:events';
import { createServer } from 'node:http';

export const model = 'doubao-seed-2-1-pro-260628';
const ark = 'https://ark.cn-beijing.volces.com/api/v3/chat/completions';

export const flash = 'deepseek-flash';
export function liveTransport(apiKey, readState) {
  return startRelay(ark, 'openai_compatible', model, apiKey, readState);
}

export function deepSeekTransport(apiKey, readState) {
  return startRelay('https://api.deepseek.com/chat/completions', 'deepseek', flash, apiKey, readState);
}

async function startRelay(upstream, provider, model, apiKey, readState) {
  const token = randomBytes(32).toString('hex');
  const requests = [];
  const frames = [];
  const server = createServer(async (req, res) => {
    if (
      req.method !== 'POST' ||
      req.url !== '/v1/chat/completions' ||
      req.headers.authorization !== 'Bearer ' + token
    ) {
      res.writeHead(403).end();
      return;
    }
    const controller = new AbortController();
    // A client may close immediately after seeing the SSE terminator, before
    // the upstream fetch yields EOF. Keep real mid-stream aborts observable.
    let done = false;
    res.on('close', () => {
      if (!done && !res.writableEnded) controller.abort();
    });
    try {
      const chunks = [];
      let size = 0;
      for await (const chunk of req) {
        size += chunk.length;
        if (size > 4 * 1024 * 1024) throw new Error('oversize');
        chunks.push(chunk);
      }
      const body = Buffer.concat(chunks);
      const data = JSON.parse(body);
      if (data.model !== model || !data.stream || requests.length >= 36) {
        console.error('Unexpected model, stream type or request count');
        res.writeHead(400).end();
        return;
      }
      // The task names its authorized targets explicitly. Block accidental inventory
      // disclosure and any non-inline image before leaving this machine.
      const toolMessages = data.messages.filter((m) => m.role === 'tool');
      const images = data.messages.flatMap((m) => m.content).filter((b) => b?.type === 'image_url');
      if (
        toolMessages.some((m) =>
          /"bundleId"|"displayName"/.test(JSON.stringify(m.content).replaceAll('\\', '')),
        ) ||
        images.some((b) => !b.image_url?.url?.startsWith('data:image/jpeg;base64,'))
      ) {
        console.error('Refusing to send application inventory or an unexpected image');
        res.writeHead(400).end();
        return;
      }
      if (!requests.length) {
        console.log(
          'QuickJS tool description present',
          data.tools.some(
            (t) => t.function?.name === 'cua_run_code' && t.function.description.includes('QuickJS'),
          ),
        );
      }
      const previous = frames.length;
      for (const image of images) {
        const bytes = Buffer.from(image.image_url.url.split(',')[1], 'base64');
        if (!frames.some((other) => other.equals(bytes))) frames.push(bytes);
      }
      const toolImages = toolMessages.flatMap((m) => m.content).filter((b) => b?.type === 'image_url');
      const freshToolImage = toolImages.some((b) =>
        frames
          .slice(previous)
          .some((bytes) => bytes.equals(Buffer.from(b.image_url.url.split(',')[1], 'base64'))),
      );
      // Local evidence only. The upstream request uses the original body.
      const { phase, text, selected, attempts, success } = readState();
      const record = {
        toolImages: toolImages.length,
        freshToolImage,
        phase,
        fresh: frames.length > previous,
        empty: text === undefined ? undefined : !text && !selected && !attempts,
        success,
        step: requests.length + 1,
        images: images.length,
        tools: toolMessages.length,
      };
      requests.push(record);
      const start = Date.now();
      const response = await fetch(upstream, {
        method: 'POST',
        body,
        redirect: 'error',
        headers: { 'Content-Type': 'application/json', Authorization: 'Bearer ' + apiKey },
        signal: AbortSignal.any([controller.signal, AbortSignal.timeout(100000)]),
      });
      record.status = response.status;
      if (!response.ok) {
        const detail = await response.json().catch(() => ({}));
        const code = detail.error?.code;
        for (const key of [
          'thinking',
          'reasoning_content',
          'image_url',
          'max_tokens',
          'temperature',
          'tool_call_id',
          'reasoning_effort',
        ]) {
          if (detail.error?.message?.includes(key)) console.error('Provider field', key);
        }
        if (/^[a-zA-Z0-9_.-]{1,55}$/.test(String(code))) record.error = code;
        res.writeHead(response.status).end('Live provider rejected the request.');
        console.error('Provider error', record);
        return;
      }
      res.writeHead(response.status, { 'content-type': response.headers.get('content-type') });
      let tail = '';
      for await (const chunk of response.body) {
        const text = tail + Buffer.from(chunk).toString('utf8');
        done ||= /(?:^|\n)data: *\[DONE\]\r?\n/.test(text);
        tail = text.slice(-32);
        res.write(chunk);
      }
      res.end();
      record.ms = Date.now() - start;
      console.log('Live model', JSON.stringify(record));
    } catch (error) {
      console.error('Transport stopped', error.name);
      res.destroy();
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  return {
    requests,
    frames,
    config: {
      provider_id: provider,
      model,
      activate: true,
      api_key: token,
      base_url: 'http://127.0.0.1:' + server.address().port + '/v1',
    },
    close() {
      server.close();
      server.closeAllConnections();
    },
  };
}
