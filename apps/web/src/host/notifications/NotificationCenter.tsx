import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type ReactNode,
} from 'react';
import { flushSync } from 'react-dom';
import { Bell, ChevronRight, Puzzle, X } from 'lucide-react';
import { useI18n } from '@/i18n/localeRuntime';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import type { usePackageComposition } from '@/plugins/packages/composition';
import { groupIssues, isLocal, type NotificationStore } from './store';
import { IncompatibleUi } from '../clientBootGraph';
import { displayText } from './displayText';
import { leaseCoordinator, subscribeCoordinatorState } from '../leaseCoordinator';
import { useStorageRisks } from './storage';
import './notifications.css';

type PackageState = Pick<
  ReturnType<typeof usePackageComposition>['status'][number],
  'id' | 'active' | 'scoped' | 'denied' | 'bound' | 'backendOnly' | 'loaded'
> & { fullViewId?: string };
const outageKey = (row: Pick<PackageState, 'id' | 'fullViewId'>) => row.fullViewId ?? row.id;
type Props = {
  store: NotificationStore;
  assembly: UiAssemblyDto;
  status: PackageState[];
  owner: string;
  view?: string;
  session: string | null;
  localIssue?: string;
  overlaySource?: string;
  closeOverlay?: () => void;
  openPlugins?: () => void;
  runtime?: string | null;
  stale?: boolean;
  refresh: () => Promise<void>;
  origin: HTMLElement | null;
  onOpen: (origin: HTMLElement | null) => void;
  children: ReactNode;
};

const Context = createContext<{
  pending: boolean;
  open: boolean;
  show: Props['onOpen'];
  storage?: string;
  store: NotificationStore;
  hasButton: boolean;
  hasWarning: boolean;
  button: (visible: boolean) => void;
  warning: (visible: boolean) => void;
} | null>(null);

// Current views mount their own host-provided chrome. Older views use the
// outlet fallback. Keep exactly one button and one live region in the DOM.
function usePrimary(legacy: boolean, register?: (visible: boolean) => void) {
  useLayoutEffect(() => {
    if (legacy || !register) return;
    register(true);
    return () => register(false);
  }, [legacy, register]);
}

function usePrimaryCount() {
  const [count, setCount] = useState(0);
  const register = useCallback((visible: boolean) => setCount((n) => (visible ? n + 1 : n - 1)), []);
  return [count > 0, register] as const;
}

export function BackgroundFailure({ source, retry }: { source: string; retry: () => void }) {
  const store = useContext(Context)?.store;
  const { t } = useI18n();
  useLayoutEffect(() => {
    if (!store) return;
    const controller = new AbortController();
    store.connect(source, controller.signal).publishNotice({
      id: 'component',
      title: t('notice.widget'),
      action: { label: t('auth.retry'), run: retry },
    });
    return () => controller.abort();
  }, [source, retry, store, t]);
  return null;
}

export function NotificationButton({ legacy = false }: { legacy?: boolean }) {
  const state = useContext(Context);
  const { t } = useI18n();
  usePrimary(legacy, state?.button);
  if (!state || (legacy && state.hasButton)) return null;
  return (
    <button
      type="button"
      className={'btn ghost icon-only host-bell' + (legacy ? ' host-bell-legacy' : '')}
      aria-label={t(state.pending ? 'notice.pending' : 'notice.title')}
      aria-expanded={state.open}
      title={t('notice.title')}
      aria-haspopup="dialog"
      onClick={(e) => state.show(e.currentTarget)}
    >
      <Bell size={15} aria-hidden />
      {state.pending && <span className="host-bell-dot" aria-hidden />}
    </button>
  );
}

export function StorageWarning({ legacy = false }: { legacy?: boolean }) {
  const state = useContext(Context);
  usePrimary(legacy, state?.warning);
  if (!state?.storage || (legacy && state.hasWarning)) return null;
  return (
    <div className="host-storage" role="alert">
      {state.storage}
    </div>
  );
}

export function TransientFeedback({ message }: { message: string }) {
  const local = useContext(Context)?.storage;
  return local ? null : (
    <div role="status" className="host-feedback">
      {message}
    </div>
  );
}

function Retry({ run }: { run: () => void | Promise<void> }) {
  const { t } = useI18n();
  const [busy, setBusy] = useState(false);
  return (
    <button
      type="button"
      className="btn sm"
      disabled={busy}
      onClick={async () => {
        setBusy(true);
        try {
          await run();
        } finally {
          setBusy(false);
        }
      }}
    >
      {t(busy ? 'common.loading' : 'auth.retry')}
    </button>
  );
}

export function UnavailableView({ retry, close }: { retry?: () => void | Promise<void>; close?: () => void }) {
  const { t } = useI18n();
  return (
    <div className="workspace-body host-view-unavailable">
      {retry ? (
        <>
          <p role="alert">{t('notice.view')}</p>
          <Retry run={retry} />
        </>
      ) : (
        <p role="status">{t('common.loading')}</p>
      )}
      {close && (
        <button className="btn sm" type="button" onClick={close}>
          {t('common.close')}
        </button>
      )}
    </div>
  );
}

function Panel({ origin, close, children }: { origin: HTMLElement; close: () => void; children: ReactNode }) {
  const { t } = useI18n();
  const dialog = useRef<HTMLDialogElement>(null);
  useLayoutEffect(() => {
    const node = dialog.current!;
    const place = () => {
      const box = origin.isConnected ? origin.getBoundingClientRect() : undefined;
      node.style.right =
        Math.max(
          8,
          Math.min(
            window.innerWidth - (box?.right || window.innerWidth),
            window.innerWidth - node.offsetWidth - 8,
          ),
        ) + 'px';
      node.style.top = Math.max(8, Math.min((box?.bottom || 38) + 6, window.innerHeight * 0.32)) + 'px';
    };
    if (node.showModal) node.showModal();
    else node.open = true;
    place();
    window.addEventListener('resize', place);
    node.querySelector('button')?.focus({ preventScroll: true });
    return () => {
      window.removeEventListener('resize', place);
      node.close?.();
      if (origin.isConnected) origin.focus({ preventScroll: true });
    };
  }, [origin]);
  return (
    <dialog
      ref={dialog}
      className="host-notifications"
      aria-label={t('notice.title')}
      aria-modal="true"
      onCancel={(e) => {
        e.preventDefault();
        close();
      }}
      onKeyDown={(e) => {
        e.stopPropagation();
        if (e.key === 'Escape' && !e.nativeEvent.isComposing) {
          e.preventDefault();
          close();
        }
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget) close();
      }}
    >
      <div>
        <header>
          <strong>{t('notice.title')}</strong>
          <button type="button" className="btn ghost icon-only" aria-label={t('common.close')} onClick={close}>
            <X size={15} />
          </button>
        </header>
        {children}
      </div>
    </dialog>
  );
}

/** Only a successful binding clears an outage. Going through loading during
 * retry keeps the same row. A scope change, disable or retirement drops it. */
function useOutages({ store, status, session, runtime, stale }: Props) {
  const { t } = useI18n();
  const previous = useRef({ store, failures: new Map<string, string | null>(), runtime, stale });
  const before = previous.current.store === store ? previous.current : undefined;
  const failures = new Map<string, string | null>();
  const broken = status.filter((row) => {
    if (!row.active || row.backendOnly || row.bound) return false;
    const key = outageKey(row);
    const scope = row.scoped ? session : null;
    if (!row.loaded && !row.denied && before?.failures.get(key) !== scope) return false;
    failures.set(key, scope);
    return true;
  });
  useLayoutEffect(() => {
    previous.current = { store, failures, runtime, stale };
    if (!before) return;
    for (const row of status) {
      if (row.active && row.bound && before.failures.get(outageKey(row)) === (row.scoped ? session : null)) {
        store.remember(row.id, t('notice.restore'));
      }
    }
    if (before.stale && !stale) store.remember('', t('notice.fresh'));
    if (before.runtime && !runtime && status.some((row) => row.id === before.runtime && row.bound)) {
      store.remember(before.runtime, t('notice.runtimeOk'));
    }
  });
  return broken;
}

const getRecoveryState = () => leaseCoordinator.isRecovering();

function PluginOutages({ rows, refresh, name, update }: {
  update?: () => void;
  rows: PackageState[];
  refresh: Props['refresh'];
  name: (id: string) => string;
}) {
  const { t } = useI18n();
  const [busy, setBusy] = useState<string>();
  const [failed, setFailed] = useState(false);
  const actionable = rows.filter(row => !(row.loaded?.error instanceof IncompatibleUi) && (row.loaded || row.denied));
  const retry = async (selected: PackageState[]) => {
    if (busy || !selected.length) return;
    setBusy(selected.length === 1 ? outageKey(selected[0]) : '*');
    setFailed(false);
    try {
      // A single assembly read covers all missing bindings. Never repeat an
      // install or another plugin operation from a notification.
      const callbacks = selected.flatMap(row => row.loaded?.retry ? [row.loaded.retry] : []);
      const jobs: Array<() => void | Promise<void>> = [...callbacks];
      if (callbacks.length !== selected.length) jobs.push(refresh);
      const results = await Promise.allSettled(jobs.map(async run => run()));
      setFailed(results.some(result => result.status === 'rejected'));
    } finally {
      setBusy(undefined);
    }
  };
  return (
    <details>
      <summary>
        <Puzzle size={14} />
        {t(rows.length === 1 ? 'notice.one' : 'notice.many', { count: rows.length })}
        <ChevronRight size={14} />
      </summary>
      {rows.map(row => {
        const key = outageKey(row);
        return (
        <div key={key} className="notice-row">
          {name(row.id)}
          {row.loaded?.error instanceof IncompatibleUi ? update
            ? <button type="button" className="btn sm" onClick={update}>{t('notice.updatePlugin')}</button>
            : <small>{t('notice.contactAdmin')}</small>
          : row.loaded || row.denied ? (
            <button type="button" className="btn sm" aria-label={t('notice.retry', { name: name(row.id) })}
              disabled={!!busy} onClick={() => void retry([row])}>
              {t(busy === key ? 'common.loading' : 'auth.retry')}
            </button>
          ) : <small>{t('common.loading')}</small>}
        </div>
        );
      })}
      {actionable.length > 1 && (
        <button type="button" className="btn sm" disabled={!!busy} onClick={() => void retry(actionable)}>
          {t(busy === '*' ? 'common.loading' : 'shell.retryAll')}
        </button>
      )}
      {failed && <p role="alert">{t('notice.failed')}</p>}
    </details>
  );
}

export function NotificationCenter(props: Props) {
  const { store, assembly, owner, view, session, localIssue, stale, runtime, refresh, origin, onOpen } = props;
  const { t, formatRelativeTime } = useI18n();
  const { current, recent } = useSyncExternalStore(store.subscribe, store.read);
  const storage = useStorageRisks().filter(
    (row) => row.owner === owner && assembly.active_plugins.includes(row.plugin),
  );
  const local = storage.find(
    (row) =>
      assembly.views.some((v) => v.full_view_id === view && v.plugin_id === row.plugin) &&
      (!row.scoped || row.session === session),
  );
  const warning = (receipt: boolean) => t(receipt ? 'notice.receipt' : 'notice.draft');
  const backgroundStorage = storage.filter((row) => row !== local);
  const recovering = useSyncExternalStore(subscribeCoordinatorState, getRecoveryState, getRecoveryState);
  const outside = (item: (typeof current)[number]) => !isLocal(item, view, session, props.overlaySource);
  // A plugin task can be inspected in its tab and in the bell. Only mark it
  // for attention while the tab is away. The active view retains its own retry.
  const issues = current.filter(item => outside(item) || (!item.source && item.viewId === 'host:plugins'));
  const broken = useOutages(props);
  const runtimeIssue = runtime && runtime !== localIssue && !localIssue?.startsWith(runtime + ':')
    && !broken.some((row) => row.id === runtime);
  const pending = !!(recovering || broken.some(row => outageKey(row) !== localIssue) || issues.some(outside)
    || stale || runtimeIssue || backgroundStorage.length);
  const name = (id: string) => {
    if (!id) return t('shell.brand');
    const key = 'notice.source.' + id;
    const translated = t(key);
    if (translated !== key) return translated;
    const label =
      assembly.settings_sections.find((row) => row.plugin_id === id)?.plugin_name ||
      assembly.views.find((row) => row.plugin_id === id)?.plugin_name ||
      assembly.slots.find((row) => row.plugin_id === id)?.title;
    if (label && label !== id && !label.includes('.') && displayText(label)) return label;
    const slug = id.split('.').pop()?.replace(/[-_]+/g, ' ');
    return slug ? slug[0].toUpperCase() + slug.slice(1) : t('notice.plugin');
  };
  const close = () => onOpen(null);
  const [failed, setFailed] = useState<{ store: NotificationStore; key: string }>();
  const failedKey = failed?.store === store ? failed.key : undefined;
  useEffect(() => {
    if (!failed) return;
    const timer = window.setTimeout(() => setFailed(undefined), 3200);
    return () => window.clearTimeout(timer);
  }, [failed]);
  const [hasButton, button] = usePrimaryCount();
  const [hasWarning, setWarning] = usePrimaryCount();
  return (
    <Context.Provider
      value={{
        store,
        pending,
        open: !!origin,
        show: onOpen,
        hasButton,
        button,
        hasWarning,
        warning: setWarning,
        storage: local && warning(local.receipt),
      }}
    >
      {props.children}
      {!origin && failedKey && current.some((i) => i.key === failedKey) && (
        <TransientFeedback message={t('notice.failed')} />
      )}
      {origin && (
        <Panel origin={origin} close={close}>
          <section>
            <h3>{t('notice.current')}</h3>
            {!pending && !issues.length && !broken.length && <p>{t('notice.empty')}</p>}
            {groupIssues(issues).map(({ id, first, rows }) => (
              <article key={id}>
                <small>{[first.kind === 'action_required' && first.title !== t('notice.required') && t('notice.required'), name(first.source), first.context].filter(Boolean).join(' · ')}</small>
                {rows.length > 1 && (
                  <div className="notice-group-heading">
                    <span>{first.title}</span>
                    <span>({rows.length})</span>
                  </div>
                )}
                {rows.map(({ key, title, detail, action }) => (
                  <div key={key}>
                    <div className="notice-row">
                      <div>
                        {rows.length === 1 && title}
                        {detail && <p>{detail}</p>}
                      </div>
                      {action && (
                        <button
                          type="button"
                          className="btn sm"
                          aria-label={rows.length > 1 ? [action.label, detail].join(' · ') : undefined}
                          onClick={async () => {
                            // Let a covered session become active before its guarded link runs.
                            if (props.overlaySource && first.source !== props.overlaySource) {
                              flushSync(() => {
                                close();
                                props.closeOverlay?.();
                              });
                            } else close();
                            setFailed(undefined);
                            try {
                              await action.run();
                            } catch {
                              setFailed({ store, key });
                            }
                          }}
                        >
                          {action.label}
                        </button>
                      )}
                    </div>
                    {failedKey === key && <p role="alert">{t('notice.failed')}</p>}
                  </div>
                ))}
              </article>
            ))}
            {!!backgroundStorage.length && (
              <article>{warning(backgroundStorage.some((row) => row.receipt))}</article>
            )}
            {runtimeIssue && (
              <article>
                <small>{name(runtime)}</small>
                {t('notice.runtime')}
              </article>
            )}
            {stale && (
              <article className="notice-row">
                {t('notice.refresh')}
                <Retry run={refresh} />
              </article>
            )}
            {recovering ? (
              <article role="status">{t('shell.reconnectingWorkspace')}</article>
            ) : !!broken.length && <PluginOutages rows={broken} refresh={refresh} name={name}
                update={assembly.host_access?.can_manage_plugins && props.openPlugins
                  ? () => { close(); props.openPlugins?.(); } : undefined} />}
          </section>
          <section>
            <h3>{t('notice.recent')}</h3>
            {!recent.length && <p>{t('notice.emptyRecent')}</p>}
            {recent.map(({ key, source, title, time, detail, owner }) => (
              <article key={key}>
                <small className="notice-row">
                  {name(source)}
                  <time dateTime={new Date(time).toISOString()}>{formatRelativeTime(time)}</time>
                </small>
                {owner ? t('notice.closed', { title }) : title}
                {detail && <p>{detail}</p>}
              </article>
            ))}
          </section>
        </Panel>
      )}
    </Context.Provider>
  );
}
