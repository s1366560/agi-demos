// Framed DSH helper with synthetic app data. It neither opens applications nor
// accepts native input operations. Delay just one response across publication.
import {existsSync, readFileSync, writeFileSync} from 'node:fs';
import {join} from 'node:path';

export function recordingDesktop(kit) {
  const file = name => join(kit.stage, name);
  kit.options.env.AGISTACK_CUA_HELPER_BIN = file('helper');
  writeFileSync(file('record'), '');
  writeFileSync(file('helper'), `#!/usr/bin/python3
import hashlib, hmac, json, os, struct, sys, threading, time
from pathlib import Path
root = Path(${JSON.stringify(kit.stage)})
lock = threading.Lock()

def send(request_id, result):
    payload = json.dumps(dict(jsonrpc="2.0",id=request_id,result=result)).encode()
    with lock:
        sys.stdout.buffer.write(struct.pack("<I",len(payload))+payload)
        sys.stdout.buffer.flush()

def release_old(request_id, result):
    (root/"ready").touch()
    for _ in range(6000):
        if (root/"resume").exists():
            send(request_id,result)
            return
        time.sleep(0.01)

while True:
    header=sys.stdin.buffer.read(4)
    if not header: break
    request=json.loads(sys.stdin.buffer.read(struct.unpack("<I",header)[0]))
    method=request["method"]
    p=request["params"]
    if method=="initialize":
        proof=hmac.new(p["secret"].encode(),p["nonce"].encode(),hashlib.sha256).hexdigest()
        result=dict(server_api_version=p["client_api_version"],nonce=p["nonce"],proof=proof)
        with (root/"record").open("a") as log:
            print(os.getpid(),file=log)
    elif method=="begin_session":
        assert p["user_id"]=="local" and p["tenant_id"]=="default"
        result=dict(input_generation="fixture",input_mode=p["input_mode"])
    elif method=="listApps":
        result=[dict(id="com.demo.Alpha",displayName="Zoom"),dict(id="com.demo.Zeta",displayName="Alpha")]
        if p["session_id"]=="cua-old":
            threading.Thread(target=release_old,args=(request["id"],result),daemon=True).start()
            continue
    elif method=="getCapabilities":
        result=dict(systemInput=False,accessibility=False,screenRecording=False)
    elif method in ("stop_session","end_session","releaseHeldInputs"):
        result=dict(released=0,stopped=True)
    else:
        raise RuntimeError("unexpected helper operation")
    send(request["id"], result)
`, {mode:0o700});
  return {
    ready: () => existsSync(file('ready')),
    resume: () => writeFileSync(file('resume'), ''),
    pids: () => readFileSync(file('record'),'utf8').trim().split('\n').filter(Boolean).map(Number),
  };
}
