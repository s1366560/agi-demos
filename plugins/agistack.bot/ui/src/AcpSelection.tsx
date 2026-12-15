import { useEffect, useState } from 'react';
import type { BotAcpPaths } from '@agistack/bot-contracts/generated/BotAcpPaths';
import type { BotAcpSelection } from '@agistack/bot-contracts/generated/BotAcpSelection';
import type { BotDefinition } from '@agistack/bot-contracts/generated/BotDefinition';
import type { BotClient } from './client';
import { Modal, useCopy } from './shared';

interface Props {
  bot: BotDefinition;
  client: BotClient;
  send: (selection: BotAcpSelection) => void;
  close: () => void;
}

export function sharingTargets(bot?: BotDefinition) {
  return bot?.acp_grants?.filter(g => bot.targets.includes(g.target) &&
    g.transport === 'docker_stdio' && (g.workspace === 'changes' || g.workspace === 'read')) ?? [];
}

function toggle(list: string[], item: string) {
  return list.includes(item) ? list.filter(x => x !== item) : [...list, item];
}

export function AcpSelection({bot, client, send, close}: Props) {
  const copy = useCopy();
  const endpoints = sharingTargets(bot);
  const [target, setTarget] = useState(endpoints[0]?.target);
  const endpoint = endpoints.find(e => e.target === target);
  const changes = endpoint?.workspace === 'changes';
  const [files, setFiles] = useState<string[]>();
  const [query, setQuery] = useState('');
  const [paths, setPaths] = useState<string[]>([]);
  const [editable, setEditable] = useState<string[]>([]);
  const [create, setCreate] = useState('');
  const [preview, setPreview] = useState<BotAcpSelection>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const { acpFiles } = client;
  const canList = bot.tools.includes('list');
  useEffect(() => {
    if (!canList) return;
    const controller = new AbortController();
    void acpFiles(bot.id, controller.signal).then(setFiles).catch(() => {
      if (!controller.signal.aborted) setFiles([]);
    });
    return () => controller.abort();
  }, [acpFiles, bot.id, canList]);
  const add = query.trim();
  const matches = files?.filter(path => !paths.includes(path) && path.includes(add)).slice(0, 10);
  const newFiles = changes ? create.split('\n').map(p => p.trim()).filter(Boolean) : [];
  const count = paths.length + newFiles.length;
  function select(path: string) {
    setPaths(toggle(paths, path));
    setEditable(editable.filter(f => f !== path));
  }
  async function verify() {
    if (!endpoint) return;
    setBusy(true);
    setError('');
    const request: BotAcpPaths = { bot_id: bot.id, target, paths, editable: changes ? editable : [], create: newFiles };
    try {
      const next = await client.previewAcp(request);
      if (next.bot_version !== bot.version || next.request.target !== target || next.workspace !== endpoint.workspace ||
          next.allow_network !== endpoint.allow_network || next.request.bot_id !== bot.id ||
          (['paths','editable','create'] as const).some(k => JSON.stringify(next.request[k]) !== JSON.stringify(request[k])) ||
          next.files.length !== paths.length || next.files.some((f,i) => f.path !== paths[i])) throw new Error();
      setPreview(next);
    } catch {
      setError(copy('无法确认文件或授权。请检查相对路径、文件大小和端点设置。未发送任何文件。',
        'Could not verify these files or permissions. Check paths, file sizes and endpoint settings. No files were sent.'));
    } finally { setBusy(false); }
  }
  return <Modal title={copy('选择外发文件','Choose files for ACP')} close={close}>
    <div className="bot-form bot-stack">
      {preview ? <>
        <strong className="bot-text">{preview.request.target} · {preview.allow_network ? copy('允许联网','Network allowed') : copy('禁止联网','No network')}</strong>
        <p>{copy('只为本次请求分享以下文件。修改和新建仍须逐项审批。','Share only these files for this request. Each proposed change still requires approval.')}</p>
        {preview.files.map(f => <div className="bot-row bot-wrap" key={f.path}>
          <code className="bot-text">{f.path}</code><span>{f.size} B</span>
          <span className="pill">{preview.request.editable.includes(f.path) ? copy('允许提出修改','May propose edits') : copy('只读','Read only')}</span>
        </div>)}
        {preview.request.create.map(path => <div className="bot-row bot-wrap" key={path}>
          <code className="bot-text">{path}</code><span className="pill">{copy('允许提出新建','May propose creation')}</span>
        </div>)}
        <div className="bot-row bot-wrap">
          <button className="btn" onClick={() => setPreview(undefined)}>{copy('重新选择','Change selection')}</button>
          <button className="btn primary" onClick={() => send(preview)}>{copy('确认并发送','Confirm and send')}</button>
        </div>
      </> : <>
        <div inert={busy} className="bot-stack">
          <label>{copy('接收者','Recipient')}
            <select className="select-input" value={target} onChange={e => {
              setTarget(e.target.value); setEditable([]); setCreate(''); setError('');
            }}>
              {endpoints.map(ep => <option key={ep.target} value={ep.target}>{ep.target}</option>)}
            </select>
          </label>
          <p>{copy('选择源文件，或输入相对路径添加其他 UTF-8 文本。候选列表不含隐藏目录、构建产物和部分配置。最多 256 个文件，每个 256 KiB，总计 2 MiB。',
            'Choose source files or enter relative paths for other UTF-8 text. Suggestions exclude hidden directories, build output and some settings. Up to 256 files, 256 KiB each and 2 MiB total.')}</p>
          <div className="bot-row">
            <input className="text-input" aria-label={copy('查找文件或输入相对路径','Find a file or enter a relative path')}
              placeholder="src/main.rs" value={query} onChange={e => setQuery(e.target.value)} />
            <button className="btn sm" disabled={!add || paths.includes(add)} onClick={() => {select(add);setQuery('');}}>
              {copy('添加路径','Add path')}
            </button>
          </div>
          <div className="bot-proposal bot-stack">
            {paths.map(path => <div className="bot-row bot-wrap" key={path}>
              <label className="bot-check bot-text"><input type="checkbox" checked onChange={() => select(path)} />{path}</label>
              {changes && <label className="bot-check"><input type="checkbox"
                aria-label={copy('允许修改 ','Allow edits to ') + path}
                checked={editable.includes(path)} onChange={() => setEditable(toggle(editable, path))} />
                {copy('允许修改','Allow edits')}</label>}
            </div>)}
            {matches?.map(path => <label className="bot-check bot-text" key={path}>
              <input type="checkbox" checked={false} onChange={() => select(path)} />{path}
            </label>)}
            {!matches?.length && !paths.length && <p>{copy('可直接输入文件的相对路径。','Enter a relative path to add a file.')}</p>}
          </div>
          {changes && <label>{copy('允许新建的路径（可选，每行一个）','New paths (optional, one per line)')}
            <textarea className="text-area" rows={2} value={create} onChange={e => setCreate(e.target.value)}/>
          </label>}
        </div>
        {error && <span role="alert">{error}</span>}
        <button className="btn primary" disabled={busy || !count || count > 256 || !endpoint} onClick={() => void verify()}>
          {copy('预览外发范围','Preview sharing')} · {count}
        </button>
      </>}
    </div>
  </Modal>;
}
