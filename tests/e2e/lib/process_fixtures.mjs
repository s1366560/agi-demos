// Tiny local peers for our real sidecars. No login state, devices or user files.
import {createHash} from 'node:crypto';
import {mkdirSync, readFileSync, writeFileSync} from 'node:fs';
import {dirname, join} from 'node:path';
import {assertBinaryExists} from './env.mjs';
import {packageProgram} from './program_package.mjs';

const literal = JSON.stringify;
const sha = contents => createHash('sha256').update(contents).digest('hex');

export function processFixtures(kit) {
  const {stage} = kit;
  const marker = file => join(stage,file);
  const file = (name,text) => {
    const path = marker(name);
    writeFileSync(path,text,{mode:0o700});
    return path;
  };
  const executable = id => join(dirname(assertBinaryExists('host')),'agistack-'+id+'-mcp');
  const prelude = `#!/usr/bin/python3
import os, sys, json, time
from pathlib import Path
root = Path(${literal(stage)})
def stamp(value):
    with (root / "record").open("a") as log:
        print(value, file=log)
def gate(name):
    if (root / (name + "-pause")).exists():
        (root / (name + "-ready")).touch()
        for _ in range(1500):
            if (root / (name + "-resume")).exists(): return
            time.sleep(0.01)
        raise TimeoutError(name)
`;
  function languageServer(version) {
    return file('language-'+version,prelude+String.raw`
version = ${literal(version)}
reader = sys.stdin.buffer
while True:
    header = reader.readline()
    if not header: break
    length = int(header.split(b":")[1])
    while reader.readline() not in (b'\r\n', b'\n', b''): pass
    rpc = json.loads(reader.read(length))
    if "id" not in rpc: continue
    response = {"jsonrpc":"2.0","id":rpc["id"]}
    if rpc["method"]=="initialize":
        response["result"]={"capabilities":{"definitionProvider":True}}
    else:
        assert rpc["method"]=="textDocument/definition"
        actual = Path.cwd().joinpath("main.c")
        assert actual.as_uri() == rpc["params"]["textDocument"]["uri"]
        gate("lsp-"+version)
        title = actual.read_text().strip()
        if title != "malformed":
            response["result"]={"uri":actual.as_uri(),"version":version,"text":title}
    data=json.dumps(response).encode()
    sys.stdout.buffer.write(("Content-Length: %d\r\n\r\n"%len(data)).encode()+data)
    sys.stdout.buffer.flush()
`);
  }
  function helper(version) {
    return file('recorder-'+version, prelude+String.raw`
import hmac,hashlib,struct
version = ${literal(version)}
reader = sys.stdin.buffer
while True:
    header = reader.read(4)
    if not header: break
    rpc = json.loads(reader.read(struct.unpack("<I",header)[0]))
    method = rpc["method"]
    p = rpc["params"]
    if method=="initialize":
        proof=hmac.new(p["secret"].encode(),p["nonce"].encode(),hashlib.sha256).hexdigest()
        result={"server_api_version":p["client_api_version"],"nonce":p["nonce"],"proof":proof}
    elif method=="begin_session":
        assert p["user_id"] and p["tenant_id"] and p["device_id"]=="record-only"
        assert len(p["session_id"]) == 64
        result={"session_id":p["session_id"],"input_mode":p["input_mode"],"input_generation":"fixture"}
    elif method=="list_apps":
        stamp("start-"+version)
        gate("cua-"+version)
        result={"apps":[{"id":"example.local","display_name":"record-only-"+version,"is_running":True}]}
        stamp("end-"+version)
    elif method=="get_app_state":
        result={"app":p["app"],"snapshot_id":"observed-"+version,"window_id":"fake-window",
            "text":"[0] Fake Button","input_mode":p["input_mode"],"input_generation":p["input_generation"]}
    elif method=="perform_action":
        assert p["action"]["kind"]=="click" and p["app"]=="com.example.record-only"
        stamp("record-click-"+version)
        gate("click-"+version)
        result={"ok":True,"session_id":p["session_id"],"input_mode":p["input_mode"],
            "input_generation":p["input_generation"]}
    else:
        raise RuntimeError("unexpected device operation")
    data=json.dumps({"jsonrpc":"2.0","id":rpc["id"],"result":result}).encode()
    sys.stdout.buffer.write(struct.pack("<I",len(data))+data)
    sys.stdout.buffer.flush()
`);
  }
  const second = marker('second');
  mkdirSync(second);
  writeFileSync(join(kit.options.workspaceDir,'main.c'),'alpha-root');
  writeFileSync(join(second,'main.c'),'beta-root');
  file('record','');
  Object.assign(kit.options.env,{
    AGISTACK_DEVICE_ID:'record-only',
    AGISTACK_CUA_HELPER_BIN:helper('one'),
    AGISTACK_LSP_COMMAND:languageServer('one'),
    AGISTACK_LSP_LANGUAGE:'c',AGISTACK_LSP_ARGS:undefined,
  });

  function publish(id,args) {
    // The real v1 bytes match the installed operator program. V2 has a
    // different signed executable and independently chooses its test peer.
    // exec replaces this launcher; there is no proxy to orphan on teardown.
    const program=executable(id);
    const previous=sha(readFileSync(program));
    const native=process.env.AGISTACK_TEST_NATIVE_PROGRAM_DIR;
    if (native) {
      // Sign a second native build directly. Its test peers come from the
      // manifest, with no inherited operator configuration or launcher.
      const candidate=readFileSync(join(native,'agistack-'+id+'-mcp'));
      const current=sha(candidate);
      if (current===previous) throw new Error('Expected a distinct binary for '+id);
      const after=packageProgram(kit,id,'1.0.0',candidate,text=>{
        const start=text.indexOf('[[runtime.mcp_servers.args_from_settings]]');
        const end=text.indexOf('[runtime.limits]');
        if (start<0 || end<=start) throw new Error('Missing program arguments for '+id);
        return text.slice(0,start)+'args = '+literal(args)+'\n\n'+text.slice(end);
      });
      return {before:kit.pack(id),after,previous,current,native:true};
    }
    const script=prelude+`
assert not any(key in os.environ for key in ("AGISTACK_BROWSER_BRIDGE_TOKEN","AGISTACK_IPC_SECRET",
    "AGISTACK_CUA_HELPER_BIN","AGISTACK_LSP_COMMAND"))
assert os.environ.get("AGISTACK_MCP_INSTANCE_ID")
binary = ${literal(program)}
stamp("exec-"+${literal(id)}+"-"+str(os.getpid()))
os.execv(binary, [binary] + ${literal(args)})
`;
    return {
      before: kit.pack(id), after:packageProgram(kit,id,'1.0.0',script),
      previous, current:sha(script), native:false,
    };
  }
  return {
    marker,second,helper,executable,
    history:()=>readFileSync(marker('record'),'utf8').trim().split('\n'),
    lsp:()=>publish('lsp',['--command',languageServer('two'),'--language','c']),
    cua:()=>publish('cua',['--helper-bin',helper('two')]),
    browser:bridge=>publish('browser',['--bridge-url',bridge.wsUrl]),
  };
}
