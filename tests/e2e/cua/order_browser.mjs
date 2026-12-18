// A real, disposable Chrome instance. The page has no external resources and
// no remote debugging interface. The model sees the order only on the canvas.
import { spawn } from 'node:child_process';
import { randomBytes, randomInt } from 'node:crypto';
import { existsSync, readdirSync } from 'node:fs';
import { createServer } from 'node:http';
import { once } from 'node:events';
import { homedir } from 'node:os';
import { join } from 'node:path';
import { terminateChildProcess, waitUntil } from '../lib/env.mjs';

export const browserId = 'com.google.chrome.for.testing';
function executable() {
  if (process.env.AGISTACK_TEST_CHROME) return process.env.AGISTACK_TEST_CHROME;
  const root = join(homedir(), 'Library/Caches/ms-playwright');
  const chrome = 'Google Chrome for Testing';
  const bin = readdirSync(root)
    .filter((x) => /^chromium-\d+$/.test(x))
    .sort()
    .reverse()
    .map((x) => join(root, x, 'chrome-mac-arm64', chrome + '.app/Contents/MacOS', chrome))
    .find(existsSync);
  if (!bin) throw new Error('Install Chrome for Testing or specify AGISTACK_TEST_CHROME');
  return bin;
}
export function makeOrder(scenario = 'order') {
  if (!['order', 'quote'].includes(scenario)) throw new Error('Unknown order scenario');
  const products = ['CEDAR', 'ORBIT', 'RIVER'].map((name) => ({ name, price: randomInt(11, 49) }));
  const quote = scenario === 'quote';
  let eligible;
  let item;
  if (quote) {
    const choices = [...products];
    const [excluded] = choices.splice(randomInt(choices.length), 1);
    excluded.price = randomInt(11, 20);
    const [winner] = choices.splice(randomInt(choices.length), 1);
    winner.price = randomInt(20, 35);
    choices[0].price = randomInt(35, 49);
    item = winner;
    eligible = [winner.name, choices[0].name];
    if (randomInt(2)) eligible.reverse();
  } else {
    item = products[randomInt(products.length)];
  }
  const code = (quote ? 'RF' : 'PO') + randomInt(10000, 99999);
  const qty = randomInt(3, 10);
  const receipt = [code, item.name, qty, item.price, qty * item.price].join(' ');
  return { scenario, products, eligible, item, qty, code, receipt };
}

function orderPage(title, order) {
  const quote = order.scenario === 'quote';
  const label = quote ? 'Vendor' : 'SKU';
  return `<!doctype html><html lang="en"><meta charset="utf-8"><meta name="google" content="notranslate"><title>${title}</title>
 <style>
 body{margin:32px auto;width:560px;background:#f1f5f6;color:#132d38;font:18px system-ui}
 canvas{background:#143d45;width:560px;height:174px;border-radius:12px}
 h1{font-size:22px;margin:0 0 16px}
 input,button{font:18px monospace;padding:12px;border-radius:8px}
 input{width:325px;border:1px solid #789;margin:10px 6px 0 0}
 button{background:#08645b;color:white;border:none}
 #result{font-weight:bold;color:#035f43;margin:12px 0}
 </style>
 <h1>Local order desk</h1>
 <canvas id="ticket" width="1120" height="348" aria-hidden="true"></canvas>
 <p>Receipt format &nbsp; &nbsp; Order &nbsp; ${label} &nbsp; Qty &nbsp; Unit &nbsp; Total</p>
 <input aria-label="Receipt" id="receipt" autocomplete="off" spellcheck="false">
 <button id="send">Submit order</button>
 <div role="status" id="result">Ready</div>
 <script>
 const ctx=document.querySelector('#ticket').getContext('2d');
 ctx.scale(2,2);
 for (const [x,caption,value] of [[28,'Order','${order.code}'],[224,'${quote ? 'Eligible vendors' : label}','${order.eligible?.join('/') ?? order.item.name}'],[475,'Qty','${order.qty}']]){
  ctx.fillStyle='#a5dbce';ctx.font='22px system-ui';ctx.fillText(caption,x,56);
  ctx.fillStyle='white';ctx.font=value.length>7?'bold 31px Menlo':'bold 39px Menlo';ctx.fillText(value,x,120)
 }
 const field=document.querySelector('#receipt'), result=document.querySelector('#result');
 document.querySelector('#send').onclick=async()=>{
   const r=await fetch(location.pathname,{method:'POST',body:field.value});
   result.textContent=r.ok?'Order accepted':'Check receipt';
 };
 fetch(location.pathname+'ready');
 </script></html>`;
}
export async function openBrowser(t, dir, order) {
  const title = 'CUA Orders ' + randomBytes(3).toString('hex');
  const path = '/' + randomBytes(16).toString('hex') + '/';
  const submissions = [];
  let ready = false;
  const server = createServer(async (req, res) => {
    res.setHeader('Cache-Control', 'no-store');
    if (req.method === 'GET' && req.url === path) {
      res.setHeader('Content-Type', 'text/html;charset=utf-8');
      return res.end(orderPage(title, order));
    }
    if (req.method === 'GET' && req.url === path + 'ready') {
      ready = true;
      return res.writeHead(204).end();
    }
    if (
      req.method === 'POST' &&
      req.url === path &&
      req.headers.origin === 'http://127.0.0.1:' + server.address().port &&
      Number(req.headers['content-length']) <= 256
    ) {
      let value = '';
      for await (const chunk of req) value += chunk;
      submissions.push(value);
      return res.writeHead(value === order.receipt ? 200 : 422).end();
    }
    res.writeHead(404).end();
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => {
    server.close();
    server.closeAllConnections();
  });
  const args = [
    '--user-data-dir=' + join(dir, 'chrome-profile'),
    '--no-first-run',
    '--disable-sync',
    '--use-mock-keychain',
    '--password-store=basic',
    '--disable-search-engine-choice-screen',
    '--disable-default-apps',
    '--disable-background-networking',
    '--no-default-browser-check',
    '--disable-extensions',
    '--disable-component-update',
    '--force-renderer-accessibility=complete',
    '--window-size=660,560',
    '--window-position=70,100',
    '--app=http://127.0.0.1:' + server.address().port + path,
  ];
  const child = spawn(executable(), args, {
    env: { HOME: dir, PATH: '/usr/bin:/bin', TMPDIR: process.env.TMPDIR },
    stdio: 'ignore',
  });
  t.after(() => terminateChildProcess(child));
  await waitUntil(() => ready, { timeoutMs: 12500, label: 'new Chrome for Testing window' });
  return { title, pid: child.pid, submissions };
}
