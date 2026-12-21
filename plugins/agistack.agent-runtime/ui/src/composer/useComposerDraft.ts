import { useEffect, useRef, useState } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { AttachmentMetaDto } from '@agistack/plugin-contracts/generated/AttachmentMetaDto';
import type { UploadAttachmentRequest } from '@agistack/plugin-contracts/generated/UploadAttachmentRequest';
import { useRecoveryStore } from '../recovery';
import { translateLocal } from '../locale';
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

interface StagedFile {
  key: string;
  file: File;
  url: string;
}

class UploadError extends Error {}

function release(files: Map<string, StagedFile>, id: string) {
  const entry = files.get(id);
  if (entry?.url) URL.revokeObjectURL(entry.url);
  files.delete(id);
}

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
export function useComposerDraft(
  sid: string | null, routes: PluginUiSdk['routes'], locale: string, draftKey?: string,
) {
  const key = sid ?? draftKey ?? '';
  const local = useRecoveryStore(key);
  const [drafts, setDrafts] = useState(() => new Map<string, Draft>());
  const current = drafts.get(key) ?? empty;
  const locks = useRef(new Map<string, symbol>());
  const files = useRef(new Map<string, StagedFile>());
  const patch = (update: (previous: Draft) => Draft) => {
    setDrafts(prev => new Map(prev).set(key, update(prev.get(key) ?? empty)));
  };

  useEffect(() => {
    const pending = locks.current;
    const staged = files.current;
    let epoch = getSessionStoreResetEpoch();
    const dispose = useSessionStore.subscribe((next, prev) => {
      if (epoch !== getSessionStoreResetEpoch()) {
        epoch = getSessionStoreResetEpoch();
        pending.clear();
        for (const id of staged.keys()) release(staged, id);
        setDrafts(new Map());
        return;
      }
      if (next.sessions === prev.sessions) return;
      const deleted = prev.sessions.filter(id => !next.sessions.includes(id));
      if (!deleted.length) return;
      deleted.forEach(id => pending.delete(id));
      for (const [id, entry] of staged) if (deleted.includes(entry.key)) release(staged, id);
      setDrafts(map => {
        const copy = new Map(map);
        deleted.forEach(id => copy.delete(id));
        return copy;
      });
    });
    return () => {
      dispose();
      pending.clear();
      for (const id of staged.keys()) release(staged, id);
    };
  }, []);

  const needsRecovery = !!key && !current.revision;
  useEffect(() => {
    if (!needsRecovery) return;
    let active = true;
    const epoch = getSessionStoreResetEpoch();
    void local.load().then(saved => {
      if (!active || epoch !== getSessionStoreResetEpoch() || !saved.draft) return;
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
  const removeAttachment = (id: string) => {
    if (locks.current.has(key)) return;
    if (files.current.get(id)?.key === key) release(files.current, id);
    patch(d => ({ ...d, staged: d.staged.filter(a => a.id !== id) }));
  };

  const run = async (task: 'uploading' | 'sending', perform: (live: () => boolean) => Promise<void>) => {
    if (locks.current.has(key)) return;
    const token = Symbol();
    const epoch = getSessionStoreResetEpoch();
    locks.current.set(key, token);
    const live = () => locks.current.get(key) === token && getSessionStoreResetEpoch() === epoch;
    patch(d => ({ ...d, [task]: true, error: null }));
    try {
      await perform(live);
    } catch (reason) {
      const error = translateLocal(
        task === 'uploading' || reason instanceof UploadError
          ? 'composer.uploadFailed'
          : 'composer.sendFailed',
        locale,
      );
      if (live()) patch(d => ({ ...d, error }));
    } finally {
      if (live()) patch(d => ({ ...d, [task]: false }));
      if (locks.current.get(key) === token) locks.current.delete(key);
    }
  };

  const upload = async (file: File, live: () => boolean) => {
    const body: UploadAttachmentRequest = {
      session_id: key, filename: file.name,
      mime_type: file.type || 'application/octet-stream', data_base64: await readFile(file),
    };
    if (!live()) throw new UploadError();
    const meta = await routes.fetch<AttachmentMetaDto>(
      '/sessions/' + encodeURIComponent(key) + '/attachments',
      { method: 'POST', body: JSON.stringify(body) },
    );
    if (!live() || meta.session_id !== key || !meta.id || meta.id.startsWith('local-')) throw new UploadError();
    const store = useSessionStore.getState();
    const attachments = store.attachmentsBySession[key] ?? [];
    if (!attachments.some(a => a.id === meta.id)) store.setSessionAttachments(key, [...attachments, meta]);
    return meta;
  };

  const attachFiles = async (incoming: FileList | null) => {
    if (!key || !incoming?.length) return;
    const selected = Array.from(incoming);
    await run('uploading', async live => {
      for (const file of selected) {
        let meta: AttachmentMetaDto;
        if (sid) {
          meta = await upload(file, live);
        } else {
          const id = 'local-' + crypto.randomUUID();
          const url = file.type.startsWith('image/') ? URL.createObjectURL?.(file) ?? '' : '';
          files.current.set(id, { key, file, url });
          meta = {
            id, session_id: key, filename: file.name, mime_type: file.type || 'application/octet-stream',
            byte_size: file.size, sha256: '', created_at_ms: Date.now(), url,
          };
        }
        if (!live()) return;
        patch(d => ({ ...d, staged: [...d.staged, meta] }));
      }
    });
  };

  const uploadStaged = async (sessionId: string, ids: string[]): Promise<string[]> => {
    if (!key || sessionId !== key) throw new UploadError();
    const epoch = getSessionStoreResetEpoch();
    const result: string[] = [];
    for (const id of ids) {
      if (!id.startsWith('local-')) {
        result.push(id);
        continue;
      }
      const entry = files.current.get(id);
      if (!entry || entry.key !== key) throw new UploadError();
      const live = () => getSessionStoreResetEpoch() === epoch && files.current.get(id) === entry;
      const meta = await upload(entry.file, live).catch(() => { throw new UploadError(); });
      if (!live()) throw new UploadError();
      // Retry only missing files after an interrupted batch.
      patch(d => ({ ...d, staged: d.staged.map(a => a.id === id ? meta : a) }));
      release(files.current, id);
      result.push(meta.id);
    }
    return result;
  };

  const send = (submit: () => void | Promise<boolean | void>, onAccepted: () => void) =>
    run('sending', async live => {
      const result = submit();
      if ((result && await result === false) || !live()) return;
      for (const attachment of current.staged) release(files.current, attachment.id);
      // Delivery atomically persisted the operation and consumed its matching draft.
      // A later user edit, even if textually identical, is a distinct draft.
      patch(d => ({
        ...d,
        staged: [],
        ...(d.revision === current.revision && { text: '', revision: d.revision + 1 }),
      }));
      if (useSessionStore.getState().activeSessionId === key) onAccepted();
    });

  return { ...current, setDraft, attachFiles, removeAttachment, uploadStaged, send };
}
