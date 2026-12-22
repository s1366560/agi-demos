import '@testing-library/jest-dom/vitest';
import { act, cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import type { PluginNotice } from '@agistack/plugin-ui-sdk';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { ChangesTabSlot } from './ChangesReviewTab';
import { ChangesDeliverablesPanel } from './ChangesDeliverablesPanel';
import { DeliverablesProvider } from './provider';

afterEach(cleanup);

function setup() {
  const notices = new Map<string,PluginNotice>();
  const ui = { notify:vi.fn(), navigate:vi.fn(), publishNotice:(item:PluginNotice)=>notices.set(item.id,item),
    withdrawNotice:vi.fn((id:string)=>notices.delete(id)) };
  const fetch = vi.fn(async (path:string) => {
    if (path.startsWith('/revert')) throw Error('private diagnostic');
    if (path.startsWith('/changes')) return [{path:'private-name',diff:'+line',status:'modified',added_lines:1,removed_lines:0}];
    return [];
  });
  const source = createTestUiSdk('agistack.deliverables', {fetch,ui,scope:{sessionId:'A',folderCount:1}});
  return {...source,ui,fetch,notices,issue:()=>[...notices.values()][0]};
}

it('keeps an uncertain revert in its panel until a new review and never resubmits it', async () => {
  const {sdk,ui,issue,notices,fetch} = setup();
  const focus = vi.fn();
  const tab = (visible:boolean) => <ChangesTabSlot sdk={sdk} config={{}} scope="session" sessionId="A"
    inject={()=>()=>{}} outlet={()=>null} props={{id:'changes',visible,focus,revision:1,update:vi.fn()}}/>;
  const page = render(tab(true));
  const revert = await screen.findByRole('button',{name:'rightbar.changes.revert'});
  fireEvent.click(revert);
  fireEvent.click((await screen.findByRole('dialog')).querySelector('button.danger') as HTMLButtonElement);
  expect(await screen.findByRole('alert')).toHaveTextContent('Revert unconfirmed');
  expect(revert).toBeDisabled();
  expect(issue().inline).toBe(true);
  expect(issue().viewId).toBeUndefined();
  page.rerender(tab(false));
  expect(issue().inline).toBe(false);
  expect(JSON.stringify(issue())).not.toMatch(/private/);
  await act(async () => { await issue().action?.run(); });
  expect(focus).toHaveBeenCalledOnce();
  page.rerender(tab(true));
  fireEvent.click(screen.getByRole('button',{name:'common.refresh'}));
  await waitFor(()=>expect(notices.size).toBe(0));
  expect(revert).toBeEnabled();
  expect(ui.notify).not.toHaveBeenCalled();
  expect(fetch.mock.calls.filter(([url])=>url.startsWith('/revert'))).toHaveLength(1);
});

it('does not treat a failed revert as success or carry it to another session', async () => {
  const {sdk,setScope,ui,issue,notices} = setup();
  const page = (show:boolean) => <DeliverablesProvider sdk={sdk}>
    {show && <ChangesDeliverablesPanel sdk={sdk}/>}
  </DeliverablesProvider>;
  const mounted = render(page(true));
  fireEvent.click(await screen.findByRole('button',{name:'Revert'}));
  fireEvent.click((await screen.findByRole('dialog')).querySelector('button.danger') as HTMLButtonElement);
  const warning = await screen.findByRole('alert');
  expect(warning).not.toHaveTextContent('private diagnostic');
  expect(warning).not.toHaveClass('ok');
  mounted.rerender(page(false));
  const old = issue();
  await act(async () => { await old.action?.run(); });
  expect(ui.navigate).toHaveBeenCalledWith('agistack.deliverables:changes');
  act(() => setScope({sessionId:'B'}));
  expect(notices.size).toBe(0);
  await old.action?.run();
  expect(ui.navigate).toHaveBeenCalledOnce();
});
