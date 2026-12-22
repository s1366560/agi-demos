// Only process IDs and RSS are read. Never collect argv, headers, socket
// endpoints, response bodies or heap dumps from the host or browser.
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { promisify } from 'node:util';
import { waitUntil } from './env.mjs';
import { id } from './plugin_soak_fixture.mjs';
import { guestSelector } from './plugin_frames.mjs';

const run = promisify(execFile);
const interval = 100;

async function processes(hostPid, browserPid) {
  const {stdout} = await run('ps',['-A','-o','pid=,ppid=,rss='],{maxBuffer:8*1024*1024});
  const rows = stdout.trim().split('\n').map(line=>line.trim().split(/\s+/).map(Number));
  const tree = root => {
    const ids = new Set([root]);
    let size;
    do {
      size = ids.size;
      for (const [pid,ppid] of rows) if (ids.has(ppid)) ids.add(pid);
    } while (ids.size !== size);
    return rows.filter(([pid])=>ids.has(pid));
  };
  const host = tree(hostPid);
  const chrome = tree(browserPid);
  assert.ok(host.length && chrome.length,'Host and Chrome must survive the measurement');
  return {
    hostKiB:host.find(([pid])=>pid===hostPid)[2],
    hostChildren:host.length-1,
    chromeTreeKiB:chrome.reduce((sum,[,,rss])=>sum+rss,0),
    chromeChildren:chrome.length-1,
  };
}

async function connections(pid) {
  try {
    const {stdout}=await run('lsof',['-nP','-a','-p',String(pid),'-iTCP','-sTCP:ESTABLISHED','-Ff']);
    return stdout.split('\n').filter(line=>line.startsWith('f')).length;
  } catch {
    // The tool is optional. An unavailable reading is never a measured zero.
    return null;
  }
}

// Run each lifetime probe inside its own sandbox. A host-level probe tracks
// frame wrappers separately, including detached frames retained after GC.
async function probeFrames(page,active) {
  const frames = page.locator(guestSelector(id));
  const wrappers = await frames.evaluateAll(elements=>{
    const refs=window.soakFrameRefs ??= [];
    const live=new Set(refs.map(ref=>ref.deref()).filter(Boolean));
    for(const el of elements) live.add(el);
    window.soakFrameRefs=Array.from(live,el=>new WeakRef(el));
    return {reachableFrames:live.size,leases:elements.map(el=>el.dataset.lease)};
  });
  const documents=await Promise.all(wrappers.leases.map((_,index)=>
    frames.nth(index).contentFrame().locator('html').evaluate((html,plugin)=>{
      const detail=[];
      dispatchEvent(new CustomEvent('soak-ping',{detail}));
      const count=key=>{
        const refs=window.soakRefs;
        refs[key]=refs[key].filter(ref=>ref.deref());
        return new Set(refs[key].map(ref=>ref.deref())).size;
      };
      const tags=Array.from(html.querySelectorAll('link[rel=stylesheet], style'));
      return {
        detail, styleNodes:tags.length, styles:tags.filter(t=>t.dataset.plugin===plugin).length,
        reachableScopeCallbacks:count('callbacks'), reachableSdks:count('sdks'),
        reachableBodies:count('bodies'), reachableModels:count('models'),
        reachableModuleEntries:count('entries'),
      };
    },id)));
  const shell=await page.locator('link[rel=stylesheet], style').evaluateAll((nodes,plugin)=>({
    styleNodes:nodes.length, panelStyles:nodes.filter(t=>t.dataset.plugin===plugin).length,
  }),id);
  assert.equal(shell.panelStyles,0,'guest stylesheet in host document');
  const sum=key=>documents.reduce((total,row)=>total+row[key],0);
  const detail=documents.flatMap(row=>row.detail);
  const perPanel=active.map(({lease})=>documents.reduce((n,row,i)=>
    n+(wrappers.leases[i]===lease ? row.styles : 0),0));
  return {
    styleNodes:shell.styleNodes+sum('styleNodes'), panelStyles:sum('styles'), perPanel,
    activeListeners:detail.length, reachableFrames:wrappers.reachableFrames,
    exactListeners:JSON.stringify(detail.sort())===JSON.stringify(active.map(a=>a.lease).sort()),
    reachableScopeCallbacks:sum('reachableScopeCallbacks'),reachableSdks:sum('reachableSdks'),
    reachableBodies:sum('reachableBodies'),reachableModels:sum('reachableModels'),
    reachableModuleEntries:sum('reachableModuleEntries'),
  };
}

export async function monitor(browser, page, hostPid) {
  const top=await browser.newBrowserCDPSession();
  const processesInfo=await top.send('SystemInfo.getProcessInfo');
  const browserPid=processesInfo.processInfo.find(p=>p.type==='browser').id;
  const dev=await page.context().newCDPSession(page);
  const sockets=new Set(), streams=new Set(), modules=new Set();
  const issued=new Set();
  dev.on('Network.webSocketCreated',e=>sockets.add(e.requestId));
  dev.on('Network.webSocketClosed',e=>sockets.delete(e.requestId));
  dev.on('Network.responseReceived',e=>{
    if(e.response.mimeType==='text/event-stream') streams.add(e.requestId);
  });
  for (const event of ['loadingFailed','loadingFinished']) {
    dev.on('Network.'+event,e=>streams.delete(e.requestId));
  }
  await dev.send('Network.enable');
  page.on('response',response=>{
    const path = new URL(response.url()).pathname;
    if(response.ok() && ['fetch','script'].includes(response.request().resourceType()) &&
       path.startsWith('/api/v1/plugins/'+id+'/leases/') && path.endsWith('.mjs')) modules.add(path);
  });
  const samples=[];
  let reading, error;
  const sample = () => {
    reading ??= processes(hostPid,browserPid).then(row=>{
      samples.push({atMs:Date.now(),...row});
      return row;
    }).catch(e=>{error=e;}).finally(()=>{reading=undefined;});
    return reading;
  };
  const timer = setInterval(sample,interval);
  async function snapshot(active) {
    await waitUntil(()=>page.workers().length>=active.length,{label:'panel Workers'});
    const before=await dev.send('Runtime.getHeapUsage');
    await dev.send('HeapProfiler.collectGarbage');
    const [after,dom,row,tcp,workers,ui] = await Promise.all([
      dev.send('Runtime.getHeapUsage'),
      dev.send('Memory.getDOMCounters'),
      sample(),connections(hostPid),
      Promise.all(page.workers().map(worker=>worker.evaluate(()=>self.name))),
      probeFrames(page,active),
    ]);
    if(error) throw error;
    const owned=workers.filter(name=>name?.startsWith('notes-')).sort();
    for (const item of active) issued.add('agistack_modules_'+item.lease);
    const tickets=(await page.context().cookies()).filter(c=>c.name.startsWith('agistack_modules_'));
    const panelCookies=tickets.filter(c=>issued.has(c.name)).length;
    assert.deepEqual(owned,active.map(a=>'notes-'+a.version).sort(),'orphaned or missing Worker');
    assert.ok(ui.exactListeners,'listener must belong to an open panel');
    // The floating window owns a body. Only the docked tab renders a title slot.
    const expected=active.length===2 ? [1,2] : active.length ? [2] : [];
    assert.deepEqual(ui.perPanel,expected,'unexpected style ownership');
    assert.equal(ui.panelStyles,expected.reduce((sum,n)=>sum+n,0),'orphaned styles');
    assert.equal(ui.reachableFrames,expected.reduce((sum,n)=>sum+n,0),'orphaned guest frame');
    assert.equal(ui.reachableScopeCallbacks,active.length,'SDK callback retained after GC');
    return {...row, ...ui, leases:active.length, leaseCookies:tickets.length, panelCookies, workers:workers.length,
      panelWorkers:owned.length, hostTcp:tcp, webSockets:sockets.size, eventStreams:streams.size,
      heapUsedBytes:before.usedSize, heapAfterGcBytes:after.usedSize, embedderAfterGcBytes:after.embedderHeapUsedSize,
      domNodes:dom.nodes, documents:dom.documents, jsEventListeners:dom.jsEventListeners,
      moduleUrls:modules.size, atMs:Date.now(),
    };
  }
  return {snapshot,samples,interval,stop:async()=>{clearInterval(timer);await reading;}};
}

export function distribution(values) {
  const data=values.filter(Number.isFinite).sort((a,b)=>a-b);
  if(!data.length) return null;
  const percentile=q=>data[Math.ceil(q*data.length)-1];
  return {count:data.length,p50:percentile(.5),p95:percentile(.95),max:data.at(-1)};
}

export function summarize(rows) {
  return Object.fromEntries([...new Set(rows.flatMap(row=>Object.keys(row)))]
    .filter(key=>!['atMs','startMs','endMs','submitted','commit','round'].includes(key))
    .map(key=>[key,distribution(rows.map(row=>row[key]))])
    .filter(([,value])=>value!==null));
}
