// Keep platform binaries fixed. The control builds use the same SemVer as V1
// so the embedded manifest and the untouched half remain identical.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {cpSync, mkdirSync, readFileSync, symlinkSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';
import {REPO_ROOT} from './env.mjs';

const source = join(REPO_ROOT,'plugins/agistack.plan-todo');
const instruction = 'Verify each step and record its evidence. Proceed with executing the plan';
export const newPrompt = 'Approved revision 1. '+instruction;
export async function planPackages(kit) {
  const dir = join(kit.stage,'release');
  const backend = join(dir,'backend');
  const entry = 'agistack-plugin.toml';
  for (const part of ['locale','ui/src','backend/src']) {
    mkdirSync(join(dir,part),{recursive:true});
    cpSync(join(source,part),join(dir,part),{recursive:true});
  }
  symlinkSync(join(source,'ui/node_modules'),join(dir,'ui/node_modules'),'dir');
  const files = new Map();
  const read = p => {
    if (!files.has(p)) files.set(p,readFileSync(join(source,p),'utf8'));
    return files.get(p);
  };
  const cargo = read('backend/Cargo.toml')
    .replaceAll('../../../crates/',join(REPO_ROOT,'crates')+'/')
    .replaceAll('../../agistack.',join(REPO_ROOT,'plugins')+'/agistack.')
    .replaceAll('../contracts"',join(source,'contracts')+'"');
  writeFileSync(join(backend,'Cargo.toml'),cargo+'\n[workspace]\n');
  cpSync(join(REPO_ROOT,'Cargo.lock'),join(backend,'Cargo.lock'));
  const ui = 'ui/src/composer.tsx';
  const logic = 'backend/src/guest/approval.rs';
  function build(name, changeUi, changeBehavior) {
    const manifest = read(entry);
    const version = name === 'v2' ? manifest.replace(/^(version = "\d+\.\d+\.)(\d+)"/m,
      (_,base,n)=>base+(Number(n)+1)+'"') : manifest;
    if (name === 'v2') assert.notEqual(version,manifest);
    writeFileSync(join(dir,entry),version);
    const card = read(ui);
    const changedCard = card.replace('<div className="hitl-actions">',
      '<div className="hitl-actions" style={{ display: "flex", flexDirection: "column", flexWrap: "nowrap", alignItems: "stretch" }}>');
    assert.notEqual(changedCard,card);
    writeFileSync(join(dir,ui),changeUi ? changedCard : card);
    // Faults exist only in this test publisher's additional signed build.
    // Trap after a successful document commit, or after the recipient replies.
    const adapter='backend/src/guest/adapter.rs';
    const production=read(adapter);
    const fault=production.replace(/self\s*\.events_request_to\(\s*target,\s*topic,\s*payload\s*\)\s*\.await/,
      `{
        let sid=payload["session_id"].as_str().unwrap_or("");
        let trip=(sid=="cut-commit" && payload["op"]=="cas" && payload["value"]["outbox"].is_object() && payload["retain"]==true)
          || (sid=="cut-receipt" && payload["require_existing"]==true && payload["operation_id"].is_string());
        let reply=self.events_request_to(target,topic,payload).await;
        if trip && reply.is_ok() { core::arch::wasm32::unreachable() }
        reply
      }`);
    if(name==='faults') assert.notEqual(fault,production);
    writeFileSync(join(dir,adapter),name==='faults'?fault:production);
    const approval = read(logic);
    const changedApproval = approval
      .replace('Plan approved. Proceed with executing the plan','Approved revision {}. '+instruction)
      .replace(/(Approved revision \{\}[^"]+",\s*)plan\.title/, '$1plan.version, plan.title');
    assert.notEqual(approval,changedApproval);
    writeFileSync(join(dir,logic),changeBehavior ? changedApproval : approval);
    const guest = 'backend/src/guest.rs';
    if (name === 'legacy') {
      // Re-create the 0.2.x delegation ABI with the current SDK.
      writeFileSync(join(dir,guest),'agistack_plugin_sdk::delegate_service!(PlanTodoGuest, PlanTodoWasmFactory, "plan-todo");\n');
      const old = JSON.parse(read('backend/src/legacy_service_v02.json'));
      const manifestV02 = manifest
        .replace(/^version = ".+"$/m, 'version = "'+old.version+'"')
        .replace('parallel = true\n','')
        .replace(/required = \[[\s\S]*?\]/,'required = '+JSON.stringify(old.permissions.required))
        .replace('[[events.intercepts]]',
          '[[events.subscribes]]\ntopic = "agent.session.deleted"\ndescription = "Evict cached mode, plan, and todo state when a session is deleted"\n\n[[events.intercepts]]');
      writeFileSync(join(dir,entry),manifestV02);
    } else writeFileSync(join(dir,guest),read(guest));
    const archive=kit.pack('plan-todo',dir,{cacheKey:'plan-'+name});
    if (name==='ui' || name==='logic') {
      const hashes=path=>execFileSync('tar',['-xOzf',path,'CHECKSUMS.sha256'],{encoding:'utf8'}).trim().split('\n');
      const original=hashes(v1);
      const current=hashes(archive);
      const code=(lines,part)=>lines.filter(line=>line.includes('  '+part+'/'));
      for (const part of ['ui','backend']) {
        const reference=code(original,part);
        assert.ok(reference.length);
        const same=part==='ui'?!changeUi:!changeBehavior;
        (same?assert.deepEqual:assert.notDeepEqual)(code(current,part),reference);
      }
    }
    return archive;
  }
  const v1 = build('v1',false,false);
  const v2 = build('v2',true,true);
  return {v1,v2,get legacy() {return build('legacy',false,false);},get faults() {return build('faults',false,false);},get uiOnly() {return build('ui',true,false);},
    get backendOnly() {return build('logic',false,true);}};
}
