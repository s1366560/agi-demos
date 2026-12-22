// Publish two compatible packages once. Their module, provider, stylesheet,
// lazy import and worker all run inside the actual leased panel.
import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { performance } from 'node:perf_hooks';

export const id = 'example.soak-notes';
export const root = '/api/v1/plugins/' + id;
export const session = 'soak-session';

export function pack(kit, version) {
  const source = join(kit.stage, 'notes-' + version);
  mkdirSync(join(source, 'ui/src'), {recursive:true});
  mkdirSync(join(source, 'locale'));
  for (const locale of ['en','zh-CN']) {
    writeFileSync(join(source,'locale', locale + '.json'), JSON.stringify({
      meta: {title:'Notes',description:'Panel lifecycle'}, ui:{},
    }));
  }
  writeFileSync(join(source,'agistack-plugin.toml'), `
schema_version = "2.1"
id = "${id}"
name = "Notes"
version = "1.0.${version}"
[runtime]
kind = "declarative"
parallel = true
[permissions]
required = ["ui:client_module", "ui:slot:rightbar.tab.body", "ui:slot:rightbar.tab.title"]
[assets]
ui_dir = "ui"
[ui]
isolation = "sandbox"
[[ui.slots]]
slot = "rightbar.tab.body"
id = "notes"
title = "Notes ${version}"
scope = "session"
renderer = "client_module"
entry = "ui/client.mjs"
export_name = "Notes"
tab = { locations = ["right", "float"], multiple = true, keep_mounted = true }
[[ui.slots]]
slot = "rightbar.tab.title"
id = "notes"
title = "Notes"
scope = "session"
renderer = "client_module"
entry = "ui/client.mjs"
export_name = "Title"
`);
  writeFileSync(join(source,'ui/src/panel.css'), '.shared-note { letter-spacing: '+version+'.125px; }');
  writeFileSync(join(source,'ui/src/late.ts'), 'export const format = (s:string) => ' +
    (version === 1 ? 's.toUpperCase()' : 'Array.from(s).reverse().join("")'));
  writeFileSync(join(source,'ui/src/echo.ts'), `
    // Opaque-origin frames cannot fetch module Workers from blob:null URLs
    // in Chromium. Keep the lazy ESM chunk and give its own classic Worker
    // a document-local script URL, revoked with the component.
    export const echo = new Blob([
      'self.onmessage=event=>postMessage(event.data);postMessage(null);'
    ], {type:'text/javascript'});
  `);
  writeFileSync(join(source,'ui/src/index.tsx'), `
    import {createContext,useContext,useEffect,useRef,useState} from 'react';
    import {usePluginSdk} from '@agistack/plugin-ui-sdk';
    import './panel.css';
    // A browser can retain the evaluated ESM even when its SDK and panel
    // have gone away. None of these observations should keep them alive.
    const refs=(window as any).soakRefs ??= {callbacks:[],sdks:[],entries:[],bodies:[],models:[]};
    refs.entries.push(new WeakRef(Notes));
    const Step = createContext(0);
    export const agistackUi = {
      sdkVersion:1, translations:{en:{apply:'Apply ${version}'}},
      provider:({children}:React.PropsWithChildren)=><Step.Provider value={${version}}>{children}</Step.Provider>,
    };
    export function Title(){return <span>Notes ${version}</span>;}
    export function Notes(){
      const sdk=usePluginSdk(), step=useContext(Step);
      const worker=useRef<Worker | null>(null);
      const body=useRef<HTMLDivElement | null>(null);
      const model=useRef({calls:0});
      const [ready,enable]=useState(false);
      const [result,set]=useState({n:0,value:''});
      const [text,edit]=useState('');
      useEffect(()=>{
        const update=()=>sdk.scope.getSnapshot().sessionId;
        const unsubscribe=sdk.scope.subscribe(update);
        refs.callbacks.push(new WeakRef(update));
        refs.sdks.push(new WeakRef(sdk));
        refs.bodies.push(new WeakRef(body.current!));
        refs.models.push(new WeakRef(model.current));
        const probe=(event:Event)=>(event as CustomEvent).detail.push(sdk.execution!.id);
        window.addEventListener('soak-ping',probe);
        let live=true;
        let url:string|undefined;
        import('./echo').then(({echo})=>{
          if(!live) return;
          url=URL.createObjectURL(echo);
          const thread=new Worker(url,{name:'notes-${version}'});
          thread.onmessage=e=>{
            if(e.data===null) enable(true);
            else set({n:++model.current.calls,value:e.data});
          };
          worker.current=thread;
        });
        return ()=>{
          unsubscribe();
          window.removeEventListener('soak-ping',probe);
          live=false;
          worker.current?.terminate();
          if(url) URL.revokeObjectURL(url);
        };
      },[sdk]);
      async function apply(){
        const value=(await import('./late')).format(text);
        worker.current?.postMessage([sdk.scope.getSnapshot().sessionId,step,value].join('/'));
      }
      return <div ref={body} className="shared-note" data-testid="notes-${version}" data-lease={sdk.execution!.id}
          data-generation={sdk.execution!.generation} data-ready={String(ready)}>
        <input aria-label="Draft" value={text} onChange={e=>edit(e.target.value)}/>
        <button disabled={!ready} onClick={apply}>{sdk.ui.translate('apply')}</button>
        <output data-count={result.n}>{result.value}</output>
      </div>;
    }
  `);
  return kit.pack(id,source);
}

// The real signed archive travels over loopback to the local publisher's
// staging path. No external CDN latency is included in this measurement.
export async function feed(t, archive, destination) {
  const bytes = readFileSync(archive);
  const server = createServer((_,res) => {
    res.writeHead(200, {'content-length':bytes.length, 'cache-control':'no-store'});
    res.end(bytes);
  });
  await new Promise((resolve,reject)=>server.once('error',reject).listen(0,'127.0.0.1',resolve));
  t.after(()=>new Promise(resolve=>{server.close(resolve);server.closeAllConnections();}));
  const url = 'http://127.0.0.1:'+server.address().port+'/notes.agipkg';
  return async () => {
    const began=performance.now();
    const response = await fetch(url, {redirect:'error'});
    assert.equal(response.status,200);
    const body = Buffer.from(await response.arrayBuffer());
    const received=performance.now();
    assert.ok(bytes.equals(body),'package transfer mismatch');
    writeFileSync(destination,body);
    return {bytes:bytes.length, downloadMs:received-began, stageMs:performance.now()-received};
  };
}
