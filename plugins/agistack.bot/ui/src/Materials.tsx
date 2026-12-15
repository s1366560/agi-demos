import { useEffect, useRef, useState } from 'react';
import { ChevronLeft, ChevronRight, File, FileText, Link2, RotateCw } from 'lucide-react';

import { useI18n } from '@agistack/plugin-ui-sdk';
import { errorText } from './client';
import { Modal, useCopy } from './shared';

import type { BotMaterial } from '@agistack/bot-contracts/generated/BotMaterial';
import type { BotMaterialInput } from '@agistack/bot-contracts/generated/BotMaterialInput';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';

interface Props {
  allowLinks: boolean;
  close: () => void;
  save: (input: BotMaterialInput) => Promise<BotMaterial>;
}

export const materialIcons = { file: File, page: FileText, link: Link2 };
const maxBytes = 128 * 1024;

function textFile(file: File) {
  return new Promise<string>((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error());
    reader.onload = () => {
      try {
        const text = new TextDecoder('utf-8', {fatal: true}).decode(reader.result as ArrayBuffer);
        if (text.includes('\0') || !text.trim()) throw new Error();
        resolve(text);
      } catch (e) { reject(e); }
    };
    reader.readAsArrayBuffer(file);
  });
}

function validLink(source: string) {
  try {
    const url = new URL(source);
    return url.protocol === 'https:' && url.hostname.includes('.') && !url.port && !url.username && !url.password
      && !/^[0-9.]+$/.test(url.hostname) && !url.hostname.includes(':') && source.length <= 2048;
  } catch { return false; }
}

export function MaterialEditor({ initial, allowLinks, close, save }: Props & { initial: BotMaterialInput }) {
  const copy = useCopy();
  const [input, setInput] = useState(initial);
  const [error, setError] = useState('');
  const [working, setWorking] = useState(false);
  const reading = useRef(0);
  const title = copy('添加资料', 'Add material');
  const kinds = {
    file: copy('文件', 'File'), link: copy('公开链接', 'Public link'), page: copy('页面', 'Page'),
  };
  const tooLarge = new TextEncoder().encode(input.content).length > maxBytes;
  const valid = input.kind === 'link' ? allowLinks && validLink(input.source)
    : input.content.trim() && input.title.trim() && !tooLarge;

  async function select(file?: File) {
    const generation = ++reading.current;
    setError('');
    setInput({...input, title: '', content: ''});
    if (!file) return;
    if (file.size > maxBytes) {
      setError(copy('文件不能超过 128 KiB。', 'Choose a file no larger than 128 KiB.'));
      return;
    }
    try {
      const content = await textFile(file);
      if (reading.current === generation) setInput({ ...input, title: file.name, content });
    } catch {
      if (reading.current === generation) setError(copy('请选择有效的 UTF-8 文本文件。', 'Choose a valid UTF-8 text file.'));
    }
  }

  async function submit() {
    if (!valid || working) return;
    setWorking(true);
    setError('');
    try {
      await save({ ...input, source: input.source.trim(), title: input.title.trim() });
      close();
    } catch (e) {
      setError(errorText(e));
      setWorking(false);
    }
  }
  return <Modal title={title} close={() => { if (!working) close(); }}>
    <div className="bot-tabs bot-row">
      {(Object.keys(kinds) as (keyof typeof kinds)[]).map(kind => {
        const Icon = materialIcons[kind];
        return <button key={kind} disabled={working} aria-pressed={kind === input.kind} onClick={() => {
          if (kind === input.kind) return;
          ++reading.current;
          setError('');
          setInput({ ...input, kind, source: '', title: '', content: '' });
        }}><Icon size={14} />{kinds[kind]}</button>;
      })}
    </div>
    <div className="bot-form bot-stack">
      {input.kind === 'file' && <>
        <label>{copy('选择文件', 'Choose file')}
          <input type="file" disabled={working} accept="text/*,.md,.csv,.json,.log,.toml,.yaml,.yml"
            onChange={e => void select(e.target.files?.[0])} />
        </label>
        <p>{copy('支持 UTF-8 文本、Markdown、CSV 等文本文件，最大 128 KiB。',
          'Choose a UTF-8 text, Markdown or CSV file up to 128 KiB.')}</p>
        {input.content && <pre className="bot-material-text">{input.content}</pre>}
      </>}
      {input.kind === 'link' && <>
        {!allowLinks && <p className="bot-alert">{copy('请在此 Bot 的「连接」中启用公开链接。',
          'Enable public links in Connections for this Bot.')}</p>}
        <label>{copy('公开 HTTPS 链接', 'Public HTTPS URL')}
          <input type="url" disabled={working || !allowLinks} className="text-input" placeholder="https://example.org"
            value={input.source} onChange={e => setInput({ ...input, source: e.target.value })} />
        </label>
        {input.source && !validLink(input.source) &&
          <p role="alert">{copy('请使用公开 HTTPS 域名，不含凭据和自定义端口。', 'Use a public HTTPS domain without credentials or custom ports.')}</p>}
        <p>{copy('保存时抓取一次，后续仅在你手动刷新时更新。请勿填写带令牌的链接。',
          'Fetched once on save. Refresh manually for a new snapshot. Avoid links containing access tokens.')}</p>
      </>}
      {input.kind !== 'file' && <label>
        {input.kind === 'page' ? copy('标题', 'Title') : copy('标题（可选）', 'Title (optional)')}
        <input className="text-input" maxLength={120} disabled={working}
          value={input.title} onChange={e => setInput({ ...input, title: e.target.value })} />
      </label>}
      {input.kind === 'page' && <label>{copy('正文', 'Contents')}
        <textarea rows={9} className="text-area" disabled={working}
          value={input.content} onChange={e => setInput({ ...input, content: e.target.value })} />
      </label>}
      {tooLarge && <p role="alert">{copy('正文超过 128 KiB。', 'Contents exceed 128 KiB.')}</p>}
      <p>{copy('保存的内容可作为此 Bot 的参考资料，并随请求发送给所选模型。',
        'Saved content may be included as reference data in requests to this Bot’s model.')}</p>
      {error && <p role="alert">{error}</p>}
    </div>
    <footer className="bot-row">
      <button className="btn ghost" disabled={working} onClick={close}>{copy('取消', 'Cancel')}</button>
      <button className="btn primary" disabled={working || !valid} onClick={() => void submit()}>
        {working ? copy('保存中…', 'Saving…') : copy('保存', 'Save')}
      </button>
    </footer>
  </Modal>;
}

export function MaterialPreview({ item, sdk, allowLinks, save, close }: Props & {
  item: BotMaterial; sdk: PluginUiSdk;
}) {
  const copy = useCopy();
  const {locale} = useI18n();
  const [doc, setDoc] = useState(item);
  const [latest, setLatest] = useState(item.version);
  const [working, setWorking] = useState(false);
  const [error, setError] = useState('');
  const http = useRef(sdk.routes);
  http.current = sdk.routes;
  const id = encodeURIComponent(item.id);
  const path = '/material?conversation_id=' + encodeURIComponent(item.conversation_id) + '&id=' + id;
  async function version(number: number, signal?: AbortSignal) {
    setWorking(true);
    setError('');
    try {
      const next = await http.current.fetch<BotMaterial>(path + '&version=' + number, {signal, cache:'no-store'});
      if (!signal?.aborted) setDoc(next);
    } catch (e) {
      if (!signal?.aborted) setError(errorText(e));
    } finally {
      if (!signal?.aborted) setWorking(false);
    }
  }
  useEffect(() => {
    const controller = new AbortController();
    void version(item.version, controller.signal);
    return () => controller.abort();
  }, [path, item.version]);

  async function refresh() {
    setWorking(true);
    setError('');
    try {
      const next = await save({
        conversation_id:item.conversation_id, refresh_id:item.id, kind:'link', source:'', title:'', content:'',
      });
      setDoc(next);
      setLatest(next.version);
    } catch (e) { setError(errorText(e)); }
    finally { setWorking(false); }
  }
  return <Modal title={doc.title} close={close}>
    <div className="bot-form bot-stack">
      <div className="bot-row bot-wrap">
        <time>{new Date(doc.created_at).toLocaleString(locale)}</time>
        <span className="pill">v{doc.version}</span>
      </div>
      {doc.source && <code className="bot-text">{doc.source}</code>}
      {error && <p role="alert">{error}</p>}
      <pre className="bot-material-text">{working ? copy('正在加载…', 'Loading…') : doc.content}</pre>
      <details><summary>{copy('快照摘要', 'Snapshot digest')}</summary><code className="bot-text">{doc.digest}</code></details>
    </div>
    <footer className="bot-row">
      {latest > 1 && <>
        <button className="btn icon-only" disabled={working || doc.version <= 1}
          aria-label={copy('上一版本', 'Previous version')} onClick={() => void version(doc.version - 1)}><ChevronLeft size={15}/></button>
        <button className="btn icon-only" disabled={working || doc.version >= latest}
          aria-label={copy('下一版本', 'Next version')} onClick={() => void version(doc.version + 1)}><ChevronRight size={15}/></button>
      </>}
      {doc.kind === 'link' && <button className="btn" disabled={working || !allowLinks || doc.version !== latest}
        title={!allowLinks ? copy('公开链接授权已关闭', 'Public link access is off') : undefined}
        onClick={() => void refresh()}><RotateCw size={14} />{copy('刷新链接', 'Refresh link')}</button>}
      <button className="btn ghost" onClick={close}>{copy('关闭预览', 'Close preview')}</button>
    </footer>
  </Modal>;
}
