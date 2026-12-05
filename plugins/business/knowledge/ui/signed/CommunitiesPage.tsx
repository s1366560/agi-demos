import { useCallback, useEffect, useState } from 'react';
import { createRoot } from 'react-dom/client';

import type { RichPageRuntime } from '../../../../../sdk/memstack-plugin-sdk/src/pageRuntime';

type Community = {
  uuid?: string;
  id?: string;
  name?: string;
};

type PageCopy = {
  title: string;
  refresh: string;
  empty: string;
  showing: (count: number, total: number) => string;
};

const COPY: Record<'en' | 'zh', PageCopy> = {
  en: {
    title: 'Communities',
    refresh: 'Refresh',
    empty: 'No communities found',
    showing: (count, total) => `Showing ${count} of ${total} communities`,
  },
  zh: {
    title: '社区',
    refresh: '刷新',
    empty: '未找到社区',
    showing: (count, total) => `显示 ${count} / ${total} 个社区`,
  },
};

function copyFor(locale: string): PageCopy {
  return locale.startsWith('zh') ? COPY.zh : COPY.en;
}

function Communities({ host }: { host: RichPageRuntime }) {
  const [text, setText] = useState(COPY.en);
  const [rows, setRows] = useState<Community[] | null>(null);
  const [total, setTotal] = useState(0);
  const [error, setError] = useState('');

  const load = useCallback(async () => {
    setError('');
    const scope = await host.getContext();
    setText(copyFor(scope.locale));
    try {
      const result = (await host.invoke('list-communities', { limit: 50, offset: 0 })) as {
        communities: Community[];
        total: number;
      };
      setRows(result.communities);
      setTotal(result.total);
    } catch (cause) {
      setRows([]);
      setTotal(0);
      setError(cause instanceof Error ? cause.message : String(cause));
    }
  }, [host]);

  useEffect(() => {
    void load();
  }, [load]);

  return (
    <main data-testid="communities-list-root" style={{ font: '14px system-ui', margin: 16 }}>
      <h1>{text.title}</h1>
      <button type="button" onClick={() => void load()}>
        {text.refresh}
      </button>
      {error ? <p data-testid="error-message">{error}</p> : null}
      {rows && rows.length === 0 ? <p>{text.empty}</p> : null}
      {rows && rows.length > 0 ? <p>{text.showing(rows.length, total)}</p> : null}
      <ul>
        {rows?.map((row, index) => (
          <li key={row.uuid ?? row.id ?? String(index)} data-testid="community-card">
            {row.name}
          </li>
        ))}
      </ul>
    </main>
  );
}

createRoot(document.getElementById('root')!).render(<Communities host={window.memstack} />);
