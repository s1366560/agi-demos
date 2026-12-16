import { useEffect, useRef, useState } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { AttachmentMetaDto } from '@agistack/plugin-contracts/generated/AttachmentMetaDto';
import type { UploadAttachmentRequest } from '@agistack/plugin-contracts/generated/UploadAttachmentRequest';
import { useRecoveryStore } from '../recovery';
import { getSessionStoreResetEpoch, useSessionStore } from '../sessionStore';

interface Draft {
  text: string;
  revision: number;
  staged: AttachmentMetaDto[];
  uploading: boolean;
  sending: boolean;
  error: string | null;
}
const empty: Draft = {
  text: '', revision: 0, staged: [], uploading: false, sending: false, error: null,
};

function readFile(file: File): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => {
      const result = typeof reader.result === 'string' ? reader.result : '';
      resolve(result.slice(result.indexOf(',') + 1));
    };
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(file);
  });
}

/** Text uses the recovery store. Staged files remain local to the session until sent. */
export function useComposerDraft(sid: string | null, routes: PluginUiSdk['routes'], locale: string) {
  const key = sid ?? '';
  const local = useRecoveryStore(key);
  const [drafts, setDrafts] = useState(() => new Map<string, Draft>());
  const current = drafts.get(key) ?? empty;
  const locks = useRef(new Map<string, symbol>());
  const patch = (update: (previous: Draft) => Draft) => {
    setDrafts(prev => new Map(prev).set(key, update(prev.get(key) ?? empty)));
  };

  useEffect(() => {
    const pending = locks.current;
    const dispose = useSessionStore.subscribe((next, prev) => {
      if (next.sessions === prev.sessions) return;
      const deleted = prev.sessions.filter(id => !next.sessions.includes(id));
      if (!deleted.length) return;
      deleted.forEach(id => pending.delete(id));
      setDrafts(map => {
        const copy = new Map(map);
        deleted.forEach(id => copy.delete(id));
        return copy;
      });
    });
    return () => { dispose(); pending.clear(); };
  }, []);

  const needsRecovery = !!sid && !current.revision;
  useEffect(() => {
    if (!needsRecovery) return;
    let active = true;
    void local.load().then(saved => {
      if (!active || !saved.draft) return;
      setDrafts(prev => {
        const entry = prev.get(key) ?? empty;
        if (entry.revision !== 0) return prev;
        return new Map(prev).set(key, { ...entry, text: saved.draft, revision: 1 });
      });
    });
    return () => { active = false; };
  }, [local, key, needsRecovery]);

  const setDraft = (text: string) => {
    patch(d => ({ ...d, text, revision: d.revision + 1 }));
    void local.saveDraft(text);
  };
  const removeAttachment = (id: string) => patch(d => ({
    ...d, staged: d.staged.filter(a => a.id !== id),
  }));

  const run = async (task: 'uploading' | 'sending', perform: (live: () => boolean) => Promise<void>) => {
    if (locks.current.has(key)) return;
    const token = Symbol();
    const epoch = getSessionStoreResetEpoch();
    locks.current.set(key, token);
    const live = () => locks.current.get(key) === token && getSessionStoreResetEpoch() === epoch;
    patch(d => ({ ...d, [task]: true, error: null }));
    try {
      await perform(live);
    } catch {
      const error = task === 'uploading'
        ? (locale === 'zh-CN' ? '附件上传失败。' : 'Attachment upload failed.')
        : (locale === 'zh-CN' ? '发送失败，已保留输入。' : 'Send failed. Your draft is preserved.');
      if (live()) patch(d => ({ ...d, error }));
    } finally {
      if (live()) patch(d => ({ ...d, [task]: false }));
      if (locks.current.get(key) === token) locks.current.delete(key);
    }
  };

  const attachFiles = async (files: FileList | null) => {
    if (!sid || !files?.length) return;
    await run('uploading', async live => {
      for (const file of Array.from(files)) {
        const body: UploadAttachmentRequest = {
          session_id: sid, filename: file.name,
          mime_type: file.type || 'application/octet-stream', data_base64: await readFile(file),
        };
        if (!live()) return;
        const meta: AttachmentMetaDto = await routes.fetch<AttachmentMetaDto>(
          '/sessions/' + encodeURIComponent(sid) + '/attachments',
          { method: 'POST', body: JSON.stringify(body) },
        );
        if (!live()) return;
        if (meta.session_id !== sid) throw new Error('Attachment session mismatch');
        patch(d => ({ ...d, staged: [...d.staged, meta] }));
        const store = useSessionStore.getState();
        const attachments = store.attachmentsBySession[sid] ?? [];
        if (!attachments.some(a => a.id === meta.id)) store.setSessionAttachments(sid, [...attachments, meta]);
      }
    });
  };

  const send = (submit: () => void | Promise<boolean | void>, onAccepted: () => void) =>
    run('sending', async live => {
      const result = submit();
      if ((result && await result === false) || !live()) return;
      // Delivery atomically persisted the operation and consumed its matching draft.
      // A later user edit, even if textually identical, is a distinct draft.
      patch(d => ({
        ...d,
        staged: d.staged.filter(a => !current.staged.includes(a)),
        ...(d.revision === current.revision && { text: '', revision: d.revision + 1 }),
      }));
      if (useSessionStore.getState().activeSessionId === sid) onAccepted();
    });

  return { ...current, setDraft, attachFiles, removeAttachment, send };
}
