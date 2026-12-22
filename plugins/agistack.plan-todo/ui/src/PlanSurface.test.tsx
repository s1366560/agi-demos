import { cleanup, fireEvent, render, screen } from '@testing-library/react';
import { afterEach, expect, it, vi } from 'vitest';
import { createTestUiSdk } from '@agistack/plugin-testkit/ui';
import { PlanSurface, type PlanSnapshot } from './PlanSurface';
import { en, zhCN } from './locale';

afterEach(cleanup);

it.each([en,zhCN])('supplies its own localized review title and forwards one decision without running a second provider', async dictionary=>{
  const fetch = vi.fn();
  const {sdk} = createTestUiSdk('agistack.plan-todo',{scope:{sessionId:'one'},fetch});
  const snapshot:PlanSnapshot = {sessionId:'one',mode:'plan',todos:[],plan:{
    session_id:'one',version:7,title:'Workspace cleanup',content_markdown:'Confirm the files',
    status:'pending_approval',updated_at_ms:1000,
  }};
  const port = {bind:vi.fn(),publish:vi.fn(),invoke:vi.fn().mockResolvedValue(undefined)};
  const ui = {...sdk.ui,translate:(key:string,values?:Record<string,string|number>)=>{
    const template = dictionary[key as keyof typeof dictionary];
    return template?.replace(/\{(\w+)\}/g,(_,name)=>String(values?.[name])) ?? key;
  }};
  const tree = (sessionId:string)=><PlanSurface sdk={{...sdk,ui}} planRole="review" planPort={port}
    planSnapshot={{...snapshot,sessionId}}/>;
  const shown = render(tree('one'));
  expect(screen.getByTestId('plan-review-card').textContent).toContain('Workspace cleanup');
  fireEvent.click(screen.getByTestId('plan-approve'));
  await screen.findByRole('button',{name:dictionary['hitl.planApprove']});
  expect(port.invoke).toHaveBeenCalledExactlyOnceWith('approve',true,7,undefined);
  expect(fetch).not.toHaveBeenCalled();
  expect(port.bind).not.toHaveBeenCalled();
  shown.rerender(tree('two'));
  expect(screen.queryByTestId('plan-review-card')).toBeNull();
});
