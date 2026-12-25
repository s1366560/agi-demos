import { act, cleanup, fireEvent, render, screen, within } from '@testing-library/react';
import { useState, type ComponentProps } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { localeRuntime } from '@/i18n/localeRuntime';
import { setHostAuthToken } from '@/services/httpBase';
import type { UiAssemblyDto } from '@/generated/UiAssemblyDto';
import { leaseCoordinator } from '../leaseCoordinator';
import { recoveryStore } from '../useRecoveryStore';
import { BackgroundFailure, NotificationButton, NotificationCenter, StorageWarning, TransientFeedback, UnavailableView } from './NotificationCenter';
import { storageReporter } from './storage';
import { NotificationStore } from './store';

type Props = ComponentProps<typeof NotificationCenter>;
const ids = ['one', 'two', 'three', 'four', 'five'];
const assembly: UiAssemblyDto = {
  active_plugins: ids, slots: [], commands: [], settings_sections: [],
  views: ids.map((id, i) => ({ plugin_id:id, plugin_name:'Panel ' + (i+1),
    full_view_id:id + ':main', asset_url:null, module_url:null, view:{ id:'main', title:'Panel ' + (i+1),
      description:'', icon:'box', nav_group:'workspace', order:i, chrome:'standard', renderer:'client_module',
      entry:null, declarative_spec:null },
  })),
};
const row = (id: string, retry = vi.fn()): Props['status'][number] => ({
  id, active:true, scoped:true, backendOnly:false, bound:false, denied:false,
  loaded: { key:id, error:Error('untrusted diagnostics'), retry },
});

function Shell(props: Partial<Props> & Pick<Props,'store'>) {
  const [origin, set] = useState<HTMLElement|null>(null);
  return <NotificationCenter status={[]} view="one:main" owner="principal" session="a"
    assembly={assembly} refresh={vi.fn()} origin={origin} onOpen={set} {...props}>
    <NotificationButton />
    <NotificationButton legacy />
    <StorageWarning />
    <StorageWarning legacy />
    {props.children}
    {props.localIssue && <UnavailableView retry={vi.fn()} />}
    <textarea aria-label="Draft" />
  </NotificationCenter>;
}

afterEach(() => {
  cleanup();
  localeRuntime.setLocale('en');
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  setHostAuthToken(null);
});

it('leaves the modern outlet registered after a standalone overlay closes', () => {
  const store = new NotificationStore();
  const {rerender} = render(<Shell store={store}><NotificationButton /></Shell>);
  rerender(<Shell store={store} />);
  expect(screen.getByRole('button')).not.toHaveClass('host-bell-legacy');
});

it('reveals covered inline issues and restores their own context before activating an action', () => {
  const store = new NotificationStore();
  const closeOverlay = vi.fn();
  const run = vi.fn(() => { expect(closeOverlay).toHaveBeenCalledOnce(); });
  store.connect('one', new AbortController().signal).publishNotice({id:'one',title:'Check item',inline:true,
    action:{label:'Inspect',run}});
  render(<Shell store={store} overlaySource="two" closeOverlay={closeOverlay} />);
  fireEvent.click(screen.getByRole('button', {name:/items need attention/}));
  fireEvent.click(screen.getByText('Inspect'));
  expect(run).toHaveBeenCalledOnce();
});

it('keeps a single accessible button when switching between older and current fullscreen views', () => {
  const store = new NotificationStore();
  const renderView = (modern: boolean) => <NotificationCenter store={store} status={[]} assembly={assembly}
    owner="principal" session="a" origin={null} onOpen={vi.fn()} refresh={vi.fn()}>
    <NotificationButton legacy />
    {modern && <NotificationButton />}
  </NotificationCenter>;
  const {rerender} = render(renderView(false));
  expect(screen.getByRole('button')).toHaveClass('host-bell-legacy');
  rerender(renderView(true));
  expect(screen.getByRole('button')).not.toHaveClass('host-bell-legacy');
  rerender(renderView(false));
  expect(screen.getByRole('button')).toHaveClass('host-bell-legacy');
});

it('shows only a dot for five background failures, and tracks each retry without a false recovery', () => {
  const store = new NotificationStore();
  const status = ids.map(id => row(id));
  const { rerender } = render(<Shell store={store} status={status} />);
  const draft = screen.getByRole('textbox');
  fireEvent.change(draft, {target:{value:'keep me'}});
  expect(screen.queryByRole('alert')).toBeNull();
  expect(screen.queryByText(/unavailable/)).toBeNull();
  const bell = screen.getByRole('button', {name:/Notifications, items/});
  fireEvent.click(bell);
  const dialog = screen.getByRole('dialog');
  expect(screen.getByRole('button', {name:'Close'})).toHaveFocus();
  const summary = screen.getByText('5 plugins unavailable');
  expect(summary.parentElement).not.toHaveAttribute('open');
  fireEvent.click(summary);
  expect(within(dialog).getAllByRole('button', {name:/Retry Panel/})).toHaveLength(5);
  expect(dialog).not.toHaveTextContent('untrusted diagnostics');
  fireEvent.click(screen.getByRole('button', {name:'Retry Panel 1'}));
  expect(status[0].loaded?.retry).toHaveBeenCalledOnce();
  expect(status[1].loaded?.retry).not.toHaveBeenCalled();
  const waiting = [{...status[0], loaded:undefined}, ...status.slice(1)];
  rerender(<Shell store={store} status={waiting} />);
  expect(screen.getByText('5 plugins unavailable')).toBeVisible();
  expect(store.read().recent).toHaveLength(0);
  rerender(<Shell store={store} status={[{...waiting[0], bound:true}, ...status.slice(1)]} />);
  expect(screen.getByText('4 plugins unavailable')).toBeVisible();
  expect(screen.getByText('Plugin available again')).toBeVisible();
  expect(screen.getByText('4 plugins unavailable').parentElement).toHaveAttribute('open');
  rerender(<Shell store={store} session="b" status={status.map(item => ({...item,bound:true}))} />);
  expect(store.read().recent).toHaveLength(1);
  expect(screen.getByText('No current issues')).toBeVisible();
  fireEvent.keyDown(dialog, { key:'Escape' });
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(bell).toHaveFocus();
  expect(draft).toHaveValue('keep me');
});

it('leaves an active failure in place and discards retired or disabled packages', () => {
  const store = new NotificationStore();
  const { rerender } = render(<Shell store={store} status={[row('one')]} localIssue="one" />);
  expect(screen.getByRole('alert')).toHaveTextContent('This view is unavailable.');
  expect(screen.getByRole('button', {name:'Notifications'})).toBeVisible();
  rerender(<Shell store={store} status={[{...row('one'),active:false}]} />);
  expect(store.read().recent).toHaveLength(0);
  rerender(<Shell store={store} status={[row('one')]} />);
  const replacement = new NotificationStore();
  rerender(<Shell store={replacement} status={[{...row('one'),bound:true}]} />);
  expect(replacement.read().recent).toHaveLength(0);
});

it('routes by view and session, closes before navigation settles and never dismisses unresolved work', async () => {
  const store = new NotificationStore();
  const owner = new AbortController();
  const api = store.connect('one', owner.signal);
  let done!: () => void;
  const run = vi.fn(() => new Promise<void>(resolve => { done = resolve; }));
  api.publishNotice({ id:'op', title:'Review result', detail:'Step 4', action:{label:'Go',run},
    sessionId:'a', viewId:'one:main', suppressWhenVisible:true });
  const { rerender } = render(<Shell store={store} />);
  expect(screen.getByRole('button', {name:'Notifications'})).toBeVisible();
  rerender(<Shell store={store} view="two:main" />);
  fireEvent.click(screen.getByRole('button',{name:/Notifications, items/}));
  fireEvent.click(screen.getByRole('button', {name:'Go'}));
  expect(run).toHaveBeenCalledOnce();
  expect(screen.queryByRole('dialog')).toBeNull();
  expect(store.read().current).toHaveLength(1);
  await act(async () => { done(); });
  rerender(<Shell store={store} session="b" />);
  fireEvent.click(screen.getByRole('button',{name:/Notifications, items/}));
  expect(screen.getByText('Step 4')).toBeVisible();
  act(() => owner.abort());
  expect(screen.queryByText('Review result')).toBeNull();
  expect(screen.getByText('No recent activity')).toBeVisible();
});

it('keeps storage failure local to the owner and session until that type of write succeeds', async () => {
  const store = new NotificationStore();
  const local = recoveryStore('principal', 'one', 'a');
  const { rerender } = render(<Shell store={store} />);
  const desktop = window.agistackDesktop;
  const operation = {kind:'send' as const,id:'1'};
  try {
    const recovery = vi.fn().mockRejectedValue(new Error('private'));
    window.agistackDesktop = {...desktop, recovery} as typeof window.agistackDesktop;
    await act(async () => { await local.saveDraft('private draft'); await local.remember(operation); });
    expect(screen.getByRole('alert')).toHaveTextContent('Not sent.');
    expect(screen.getByRole('button', {name:'Notifications'})).toBeVisible();
    rerender(<Shell store={store} session="b" />);
    expect(screen.queryByRole('alert')).toBeNull();
    expect(screen.getByRole('button', {name:/Notifications, items/})).toBeVisible();
    rerender(<Shell store={store} owner="other" />);
    expect(screen.getByRole('button', {name:'Notifications'})).toBeVisible();
    rerender(<Shell store={store} />);
    recovery.mockResolvedValue({draft:'private draft', operations:[operation]});
    await act(async () => { await local.saveDraft('private draft'); });
    expect(screen.getByRole('alert')).toHaveTextContent('Not sent.');
    await act(async () => { await local.remember(operation); });
    expect(screen.queryByRole('alert')).toBeNull();
  } finally { window.agistackDesktop = desktop; }
});

it('localizes refresh failures and records recovery only after the host confirms it', async () => {
  localeRuntime.setLocale('zh-CN');
  const store = new NotificationStore();
  const refresh = vi.fn();
  const {rerender} = render(<Shell store={store} stale refresh={refresh} />);
  fireEvent.click(screen.getByRole('button', {name:/通知中心/}));
  await act(async () => { fireEvent.click(screen.getByRole('button', {name:'重试'})); });
  expect(refresh).toHaveBeenCalledOnce();
  expect(store.read().recent).toHaveLength(0);
  rerender(<Shell store={store} />);
  expect(screen.getByText('当前没有异常')).toBeVisible();
  expect(screen.getByText('插件列表已更新')).toBeVisible();
});

it('prioritizes local write failures over floating feedback and retires previous account callbacks', () => {
  setHostAuthToken('first-test-principal');
  const report = storageReporter('principal', 'one', 'a', true);
  render(<Shell store={new NotificationStore()}><TransientFeedback message="Copied" /></Shell>);
  act(() => report(true, true));
  expect(screen.queryByText('Copied')).toBeNull();
  expect(screen.getByRole('alert')).toHaveTextContent('Not sent.');
  act(() => setHostAuthToken(null));
  act(() => setHostAuthToken('second-test-principal'));
  act(() => report(true, true));
  expect(screen.queryByRole('alert')).toBeNull();
  expect(screen.getByRole('button', {name:'Notifications'})).toBeVisible();
});

it('groups one session by title while keeping independent, accessible actions', () => {
  const store = new NotificationStore();
  const api = store.connect('one', new AbortController().signal);
  const run = vi.fn();
  for (const [sessionId,step] of [['a',1],['a',2],['b',3]] as const) {
    api.publishNotice({ id:String(step), title:'Review result', detail:'Step '+step,
      sessionId, action:{label:'Go',run:()=>{run(step);}} });
  }
  render(<Shell store={store} />);
  fireEvent.click(screen.getByRole('button',{name:/Notifications, items/}));
  expect(screen.getAllByRole('article')).toHaveLength(2);
  expect(screen.getAllByText('Review result')).toHaveLength(2);
  fireEvent.click(screen.getByRole('button',{name:/Go.*Step 2/}));
  expect(run).toHaveBeenCalledWith(2);
});

it('shows workspace reconnection inside the bell without exposing temporary plugin failures', async () => {
  let finish!: (response: Response) => void;
  vi.stubGlobal('fetch', vi.fn(() => new Promise<Response>(resolve => { finish = resolve; })));
  const remove = leaseCoordinator.register({
    leaseId:'lease-wake', onRenewed:vi.fn(), onTransientError:vi.fn(),
  });
  try {
    render(<Shell store={new NotificationStore()} status={[row('one')]} />);
    act(() => leaseCoordinator.triggerWakeRecovery());
    expect(document.querySelector('.host-banner-strip')).toBeNull();
    fireEvent.click(screen.getByRole('button', {name:/items need attention/}));
    const dialog = screen.getByRole('dialog');
    expect(within(dialog).getByRole('status')).toHaveTextContent('Reconnecting workspace');
    expect(dialog).not.toHaveTextContent(/unavailable|diagnostics/);
    await act(async () => {
      finish(Response.json({ results: [{ lease_id: 'lease-wake', status: 200 }] }));
    });
    expect(within(dialog).queryByRole('status')).toBeNull();
    expect(within(dialog).getByText('1 plugin unavailable')).toBeVisible();
  } finally {
    remove();
    leaseCoordinator.reset();
  }
});

it('retries each failed binding and refreshes the assembly only once for missing entries', async () => {
  const refresh = vi.fn(async () => {});
  const retry = vi.fn();
  const status = [row('one',retry), ...['two','three'].map(id => ({...row(id), loaded:undefined, denied:true}))];
  render(<Shell store={new NotificationStore()} status={status} refresh={refresh} />);
  fireEvent.click(screen.getByRole('button', {name:/items need attention/}));
  fireEvent.click(screen.getByText('3 plugins unavailable'));
  await act(async () => fireEvent.click(screen.getByRole('button', {name:'Retry all'})));
  expect(retry).toHaveBeenCalledOnce();
  expect(refresh).toHaveBeenCalledOnce();
});

it('keeps a visible plugin install issue inspectable without a redundant dot', () => {
  const store = new NotificationStore();
  store.connect('',new AbortController().signal).publishNotice({
    id:'task', title:'A plugin task failed.', viewId:'host:plugins', inline:true,
  });
  render(<Shell store={store} view="host:plugins" />);
  fireEvent.click(screen.getByRole('button', {name:'Notifications'}));
  expect(screen.getByRole('dialog')).toHaveTextContent('A plugin task failed.');
  expect(screen.queryByText('No current issues')).toBeNull();
});

it('keeps a failed background widget in the bell until its boundary recovers', () => {
  const store = new NotificationStore();
  const retry = vi.fn();
  const { rerender } = render(<Shell store={store}><BackgroundFailure source="one" retry={retry} /></Shell>);
  expect(document.querySelector('.host-feedback, [role=alert]')).toBeNull();
  fireEvent.click(screen.getByRole('button', {name:/Notifications, items/}));
  const dialog = screen.getByRole('dialog');
  expect(dialog).toHaveTextContent('Panel 1');
  fireEvent.click(within(dialog).getByRole('button', {name:'Retry'}));
  expect(retry).toHaveBeenCalledOnce();
  rerender(<Shell store={store} />);
  expect(store.read().current).toHaveLength(0);
  expect(screen.getByRole('button', {name:'Notifications'})).toBeVisible();
});

it('tracks independent view outages for one plugin without false restore spam or hiding sibling failures', () => {
  const store = new NotificationStore();
  const alpha = { ...row('one'), fullViewId: 'one:alpha', bound: true, loaded: undefined };
  const beta = { ...row('one'), fullViewId: 'one:beta' };
  const { rerender } = render(<Shell store={store} status={[alpha, beta]} localIssue="one:gamma" />);
  expect(screen.getByRole('button', { name: /items need attention/ })).toBeVisible();
  rerender(<Shell store={store} status={[alpha, beta]} localIssue="one:gamma" />);
  expect(store.read().recent).toHaveLength(0);
  rerender(<Shell store={store} status={[alpha, beta]} localIssue="one:beta" />);
  expect(screen.getByRole('button', { name: 'Notifications' })).toBeVisible();
  rerender(<Shell store={store} status={[alpha, { ...beta, bound: true, loaded: undefined }]} localIssue="one:beta" />);
  expect(store.read().recent).toHaveLength(1);
});
