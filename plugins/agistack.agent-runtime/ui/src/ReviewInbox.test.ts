import { afterEach, describe, expect, it, vi } from 'vitest';
import type { OperationReceipt } from '@agistack/plugin-contracts/generated/OperationReceipt';
import type { PendingToolReview } from '@agistack/plugin-contracts/generated/PendingToolReview';
import type { PluginNotice, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { ReviewInbox } from './ReviewInbox';
import { useSessionStore } from './sessionStore';

const first: PendingToolReview = {
  operation_id: 'a/b', session_id: 's', session_created_at_ms: 43, revision: 2,
  call_id: 'private-label', seq: 12, turn: 1, step: 2,
};
const second = {...first, seq: 16, step: 3};
const receipt = (revision = 2): OperationReceipt => ({
  operation_id: 'a/b', session_id: 's', session_created_at_ms: 43, revision, status:'failed',
  tool_reviews: [first,second].map(({turn,step,call_id,seq}) =>
    ({turn,step,call_id,seq,tracking_stopped:false,evidence_chars:0})),
});

function setup(fetch = vi.fn()) {
  const notices = new Map<string,PluginNotice>();
  const withdrawNotice = vi.fn((key:string) => { notices.delete(key); });
  const sdk = {
    routes: { fetch }, ui: {
      publishNotice: (n:PluginNotice) => notices.set(n.id, n), withdrawNotice,
    },
  } as unknown as PluginUiSdk;
  const jump = vi.fn(async () => true);
  const inbox = new ReviewInbox(sdk, false, jump, vi.fn());
  return {notices, withdrawNotice, jump, inbox, fetch};
}

afterEach(() => useSessionStore.getState().reset());

describe('pending tool outcomes', () => {
  it('reads through empty pages without duplicate notices and suppresses only rendered items', async () => {
    const {notices, inbox, fetch} = setup();
    fetch.mockResolvedValueOnce({items:[first],next_cursor:'x+y'})
      .mockResolvedValueOnce({items:[],next_cursor:'more'})
      .mockResolvedValueOnce({items:[first,second]});
    await inbox.scan();
    expect(fetch.mock.calls[1][0]).toContain('cursor=x%2By');
    expect(fetch.mock.calls.every(([,init]) => !init.method || init.method === 'GET')).toBe(true);
    expect(notices.size).toBe(2);
    expect([...notices.values()].map(n=>n.title+n.detail).join()).not.toContain('private-label');
    inbox.visible('s', [{id:'a/b',turn:1,seq:12}]);
    expect([...notices.values()].filter(n=>n.suppressWhenVisible)).toHaveLength(1);
    inbox.visible(null, []);
    expect([...notices.values()].some(n=>n.suppressWhenVisible)).toBe(false);
    inbox.dispose();
    expect(notices.size).toBe(0);
  });

  it('does not re-light a settled item on late pages or stale receipts', async () => {
    const {inbox, notices, withdrawNotice, fetch} = setup();
    inbox.receive(receipt());
    let finish!: (value:unknown)=>void;
    fetch.mockReturnValueOnce(new Promise(resolve => { finish=resolve; }));
    const scan = inbox.scan();
    const update = receipt(3);
    update.tool_reviews![0].outcome='verified';
    update.tool_reviews![1].outcome='uncertain';
    inbox.receive(update);
    finish({items:[first,second]});
    await scan;
    inbox.receive(receipt());
    expect(notices.size).toBe(1);
    expect(withdrawNotice).toHaveBeenCalledWith(expect.any(String),'resolved');
    update.tool_reviews![1].tracking_stopped=true;
    inbox.receive({...update, revision:4});
    expect(notices.size).toBe(0);
  });

  it('retains known items on interruption, retries and discards a retired response', async () => {
    const {inbox, notices, fetch} = setup();
    fetch.mockResolvedValueOnce({items:[first],next_cursor:'more'}).mockRejectedValueOnce(new Error('offline'));
    await inbox.scan();
    expect(notices.size).toBe(2);
    fetch.mockResolvedValueOnce({items:[second]});
    await [...notices.values()].find(n=>!n.sessionId)!.action!.run();
    expect(notices.size).toBe(1);
    fetch.mockResolvedValueOnce({items:[first,second]});
    const scan=inbox.scan();
    inbox.dispose();
    await scan;
    expect(notices.size).toBe(0);
  });

  it('refuses a re-created session and rechecks the exact operation when opening a notice', async () => {
    const {inbox, notices, jump, fetch} = setup();
    inbox.receive(receipt());
    fetch.mockResolvedValueOnce(receipt());
    await [...notices.values()][1].action!.run();
    expect(fetch.mock.calls[0][0]).toBe('/operations/a%2Fb?session_id=s');
    expect(jump).toHaveBeenCalledWith(expect.objectContaining({seq:16}),expect.any(Function));
    fetch.mockResolvedValueOnce({...receipt(),session_created_at_ms:55});
    await [...notices.values()][0].action!.run();
    expect(jump).toHaveBeenCalledTimes(1);
    expect(notices.size).toBe(0);
  });

  it('removes inaccessible items without history and rejects actions after disposal', async () => {
    const {inbox, notices, jump, fetch, withdrawNotice} = setup();
    inbox.receive(receipt());
    const action = [...notices.values()][0].action!;
    fetch.mockRejectedValueOnce({status:403});
    await action.run();
    expect(notices.size).toBe(0);
    expect(withdrawNotice).not.toHaveBeenCalledWith(expect.any(String),'resolved');
    inbox.dispose();
    await action.run();
    expect(fetch).toHaveBeenCalledTimes(1);
    expect(jump).not.toHaveBeenCalled();
  });
});

it('restarts discovery after a concurrent write and never reuses the stale cursor',async()=>{
  const {inbox, notices, fetch} = setup();
  fetch.mockResolvedValueOnce({items:[first],next_cursor:'old'})
    .mockRejectedValueOnce({status:409})
    .mockResolvedValueOnce({items:[second]});
  await inbox.scan();
  expect(fetch.mock.calls[2][0]).toBe(fetch.mock.calls[0][0]);
  expect(notices.size).toBe(1);
  expect([...notices.values()][0].detail).toContain('16');
});

it('retains a failed jump and ignores delayed reads after a competing selection',async()=>{
  const {inbox, notices, fetch, jump} = setup();
  inbox.receive(receipt());
  const firstAction = [...notices.values()][0].action!;
  fetch.mockRejectedValueOnce({status:503});
  await firstAction.run();
  expect(notices.size).toBe(2);
  expect([...notices.values()][0].detail).toContain('Try again');
  const updated = [...notices.values()];
  let release!: (value:OperationReceipt)=>void;
  fetch.mockReturnValueOnce(new Promise(resolve=>{release=resolve;}));
  const slow=updated[0].action!.run();
  fetch.mockResolvedValueOnce(receipt());
  await updated[1].action!.run();
  release(receipt());
  await slow;
  expect(jump).toHaveBeenCalledTimes(1);
  expect(jump).toHaveBeenCalledWith(expect.objectContaining({seq:16}),expect.any(Function));
});

it('treats a legacy lookup response as incomplete and does not try a write',async()=>{
  const {inbox, notices, fetch} = setup();
  fetch.mockResolvedValueOnce({operation_id:'pending',status:'not_found'});
  await inbox.scan();
  expect([...notices.values()][0].title).toMatch(/incomplete/);
  expect(fetch).toHaveBeenCalledTimes(1);
  expect(fetch.mock.calls[0][1].method).toBeUndefined();
});

it('invalidates removed sessions without erasing newer decisions in unrelated sessions',()=>{
  const {inbox, notices} = setup();
  inbox.receive(receipt(3));
  const latest=receipt(4);
  latest.tool_reviews!.forEach(r=>{ r.outcome='verified'; });
  inbox.receive(latest);
  inbox.forget('other');
  inbox.receive(receipt(3));
  expect(notices.size).toBe(0);
  inbox.forget('s');
  inbox.receive(receipt(5));
  expect(notices.size).toBe(0);
});

it('keeps sibling operations when one ID is missing',async()=>{
  const {inbox, notices, fetch} = setup();
  inbox.receive(receipt());
  inbox.receive({...receipt(),operation_id:'another'});
  fetch.mockResolvedValueOnce({operation_id:'a/b',status:'not_found'});
  await [...notices.values()][0].action!.run();
  inbox.receive(receipt());
  expect(notices.size).toBe(2);
});

it('does not undo a remote settlement when a manual read crosses a full scan',async()=>{
  const {inbox, notices, fetch} = setup();
  inbox.receive(receipt(3));
  fetch.mockResolvedValueOnce({items:[{...second,revision:4}]});
  await inbox.scan();
  inbox.receive(receipt(3));
  expect(notices.size).toBe(1);
  fetch.mockResolvedValueOnce({items:[]});
  await inbox.scan();
  inbox.receive(receipt(4));
  expect(notices.size).toBe(0);
});

it('rechecks the authorized list on a session replacement during the targeted read',async()=>{
  const {inbox, notices, jump, fetch} = setup();
  inbox.receive(receipt());
  fetch.mockRejectedValueOnce({status:409}).mockResolvedValueOnce({items:[]});
  await [...notices.values()][0].action!.run();
  expect(notices.size).toBe(0);
  expect(jump).not.toHaveBeenCalled();
  expect(fetch.mock.calls[1][0]).toContain('view=tool-reviews');
});

describe('host-managed pending review source', () => {
  function managed() {
    let open!: (id:string, revision:number) => Promise<void>;
    const release = vi.fn();
    const ui = {
      onPendingNotice: vi.fn(fn => { open = fn; return release; }),
      refreshPendingNotices: vi.fn(), showingPendingNotices: vi.fn(),
      publishNotice: vi.fn(), withdrawNotice: vi.fn(),
    };
    const fetch = vi.fn();
    const sdk = {routes:{fetch},ui} as unknown as PluginUiSdk;
    const jump = vi.fn(async()=>true);
    const inbox = new ReviewInbox(sdk,false,jump,vi.fn());
    return {inbox,ui,fetch,jump,open,release};
  }
  const id = JSON.stringify(['s',43,'a/b',16]);
  it('delegates all background reads and shows exactly the visible review without publishing', async () => {
    const {inbox,ui,fetch,jump,open,release} = managed();
    await inbox.scan();
    expect(fetch).not.toHaveBeenCalled();
    expect(ui.refreshPendingNotices).toHaveBeenCalledOnce();
    inbox.visible('s',[{id:'a/b',turn:1,seq:16}]);
    inbox.receive(receipt());
    expect(ui.showingPendingNotices).toHaveBeenLastCalledWith([id]);
    expect(ui.publishNotice).not.toHaveBeenCalled();
    fetch.mockResolvedValue(receipt());
    await open(id,2);
    expect(fetch).toHaveBeenCalledOnce();
    expect(fetch.mock.calls[0][0]).toBe('/operations/a%2Fb?session_id=s&view=pending-notice');
    expect(fetch.mock.calls[0][1].method).toBe('GET');
    expect(jump).toHaveBeenCalledWith(expect.objectContaining({seq:16}),expect.any(Function));
    const next = receipt(3);
    next.tool_reviews![1].outcome='verified';
    inbox.receive(next);
    expect(ui.showingPendingNotices).toHaveBeenLastCalledWith([]);
    inbox.dispose();
    expect(release).toHaveBeenCalledOnce();
    await open(id,2);
    expect(fetch).toHaveBeenCalledOnce();
    expect(ui.withdrawNotice).not.toHaveBeenCalled();
  });

  it('rejects a replaced session or settled action without navigation or replay', async () => {
    const {inbox,fetch,jump,open} = managed();
    const settled = receipt(3);
    settled.tool_reviews![1].tracking_stopped = true;
    fetch.mockResolvedValueOnce({...receipt(),session_created_at_ms:77}).mockResolvedValueOnce(settled);
    await expect(open(id,2)).rejects.toThrow();
    await open(id,2);
    expect(fetch.mock.calls.every(([,opts])=>opts.method==='GET')).toBe(true);
    expect(jump).not.toHaveBeenCalled();
    inbox.dispose();
  });
});
