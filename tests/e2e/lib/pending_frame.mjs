// Signed JavaScript guest + sandboxed view. Use the real plugin route,
// grant checks and generation header in both Cloud and Desktop.
import assert from 'node:assert/strict';
import {mkdirSync,writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {assertGuestBoundary,guest} from './plugin_frames.mjs';
import {installLocalPluginAndWait} from './scenario_helpers.mjs';

const id = 'example.pending';
const view = id+':review';
const source = '/api/v1/p/'+id+'/pending';
const nativeAction = '/form-policy-probe';

export async function seedPendingView(kit,host,auth) {
  const dir = join(kit.stage,id);
  mkdirSync(join(dir,'ui/src'),{recursive:true});
  mkdirSync(join(dir,'backend'),{recursive:true});
  mkdirSync(join(dir,'locale'),{recursive:true});
  for (const language of ['en','zh-CN']) {
    writeFileSync(join(dir,'locale',language+'.json'),JSON.stringify({
      meta:{title:'Check records',description:'Check records'},ui:{},
    }));
  }
  writeFileSync(join(dir,'agistack-plugin.toml'),`
schema_version = "2.1"
id = "${id}"
name = "Check records"
version = "1.0.0"
[runtime]
kind = "wasm_js"
entry = "backend/entry.mjs"
[permissions]
required = ["ui:client_module","ui:view","route:register:/pending"]
optional = ["ui:notify"]
[[permissions.declares]]
id = "${id}:read"
description = "Read records"
default_roles = ["owner","admin"]
[[routes]]
method = "GET"
path = "/pending"
auth = "required"
permission = "${id}:read"
[assets]
ui_dir = "ui"
[ui]
isolation = "sandbox"
[ui.notifications]
types = ["notice","action_required"]
actions = ["open_record"]
reasons = ["check"]
pending_source = "/pending"
[[ui.views]]
id = "review"
title = "Check records"
renderer = "client_module"
entry = "ui/client.mjs"
`);
  writeFileSync(join(dir,'backend/entry.mjs'),`
    async function handleRoute() {
      const items = [41,42].map(sequence=>({
        id:'opaque-'+sequence,revision:3,sequence,reason:'check',view_id:'${view}',
      }));
      return {status:200,body:{items}};
    }
  `);
  writeFileSync(join(dir,'ui/src/index.tsx'),`
    import {useEffect,useState} from 'react';
    import {usePluginSdk} from '@agistack/plugin-ui-sdk';
    export default function Records() {
      const {ui} = usePluginSdk();
      const [record,set] = useState('waiting');
      const [blocked,report] = useState(false);
      useEffect(()=>{
        const check = (event:SecurityPolicyViolationEvent)=>{
          if(event.effectiveDirective==='form-action' && event.disposition==='enforce') report(true);
        };
        document.addEventListener('securitypolicyviolation',check);
        return ()=>document.removeEventListener('securitypolicyviolation',check);
      },[]);
      useEffect(()=>{
        ui.publishNotice!({id:'forged',kind:'action_required',title:'forged notice',reason:'check'});
        return ui.onPendingNotice!((id,revision)=>{
          if (id==='opaque-41') throw Error('private read failure');
          set(id+'@'+revision);
          ui.showingPendingNotices!([id]);
        });
      },[ui]);
      return <div>
        <output data-testid="pending-opened">{record}</output>
        <form onSubmit={event=>{event.preventDefault();ui.refreshPendingNotices!();}}>
          <button type="submit">Check again</button>
        </form>
        <form action="${nativeAction}" method="post">
          <button type="submit">Native submit</button>
        </form>
        {blocked && <output data-testid="form-action-blocked">Blocked</output>}
      </div>;
    }
  `);
  const task = await installLocalPluginAndWait(host,kit.pack(id,dir),{auth,acceptRisk:false});
  assert.equal(task.status,'done',task.error);
}

export async function exercisePendingView(page) {
  const nav = page.getByTestId('nav-view-'+view);
  const bell = page.locator('.host-bell:visible').first();
  const dialog = page.locator('.host-notifications');
  const review = guest(page,id);
  const output = review.getByTestId('pending-opened');
  const reads = [];
  let nativeRequests = 0;
  const record = request=>{
    const path = new URL(request.url()).pathname;
    if (path===nativeAction) nativeRequests++;
    if (path !== source) return;
    reads.push([request.method(),!!request.headers()['x-agistack-plugin-generation']]);
  };
  page.on('request',record);
  await nav.waitFor();
  const next = () => page.waitForResponse(r=>new URL(r.url()).pathname===source);
  const response = next();
  await page.evaluate(()=>window.dispatchEvent(new Event('online')));
  assert.equal((await response).status(),200);
  await nav.click();
  await output.waitFor();
  await assertGuestBoundary(output);
  assert.equal(await output.textContent(),'waiting');
  // Both the iframe and the host CSP must permit JS submit events. Native
  // form navigation must still be denied before any request reaches the host.
  await review.getByRole('button',{name:'Native submit'}).click();
  await review.getByTestId('form-action-blocked').waitFor();
  assert.equal(nativeRequests,0);
  await bell.click();
  const actions = dialog.getByRole('button',{name:/View record|查看记录/});
  await actions.nth(1).waitFor();
  assert.equal(await actions.count(),2);
  assert.doesNotMatch(await dialog.innerText(),/opaque-|forged notice/);
  await dialog.locator('.notice-row').filter({hasText:/41/}).getByRole('button').click();
  const feedback = page.locator('.host-feedback').filter({hasText:/Could not complete the action|操作未完成/});
  await feedback.waitFor();
  assert.doesNotMatch(await feedback.innerText(),/private read failure/);
  assert.equal(await output.textContent(),'waiting');
  await bell.click();
  await actions.nth(1).waitFor();
  await dialog.locator('.notice-row').filter({hasText:/42/}).getByRole('button').click();
  await output.filter({hasText:'opaque-42@3'}).waitFor();
  await bell.click();
  await dialog.locator('.notice-row').filter({hasText:/41/}).waitFor();
  await actions.nth(1).waitFor({state:'detached'});
  await page.keyboard.press('Escape');
  const chat = page.getByTestId('nav-view-agistack.agent-runtime:chat');
  await chat.click();
  await output.waitFor({state:'detached'});
  await nav.click();
  await output.waitFor();
  assert.equal(await output.textContent(),'waiting','no replay after re-registration');
  const [refresh] = await Promise.all([next(),review.getByRole('button',{name:'Check again'}).click()]);
  assert.equal(refresh.status(),200);
  assert.equal(nativeRequests,0);
  await bell.click();
  await actions.nth(1).waitFor();
  assert.ok(reads.length >= 2 && reads.every(([verb,fenced])=>verb==='GET' && fenced));
  page.off('request',record);
  await page.keyboard.press('Escape');
  await chat.click();
}
