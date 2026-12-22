import { afterEach, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@testing-library/react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import { ScheduleSurfaces } from './ScheduleSurfaces';

afterEach(cleanup);

it('keeps the workflow observer alive and limits its deep link to the current schedule page', () => {
  const navigate = vi.fn();
  const makeSdk = (pluginId:string) => ({pluginId,ui:{navigate}} as unknown as PluginUiSdk);
  const schedule = {id:'agistack.orchestration',view:'agistack.orchestration:schedules',key:'s',
    Component: () => <div data-testid="schedule" />};
  const flow = {id:'agistack.workflows',view:'agistack.workflows:workflows',key:'w',
    Component: ({viewMounted,open}:Record<string,unknown>) => <button data-testid="observer"
      disabled={typeof open !== 'function'} onClick={()=>(open as ()=>void)()}>{String(viewMounted)}</button>};
  const tree = (active:string, enabled=true) => <ScheduleSurfaces views={{schedule:enabled?schedule:undefined,flow}}
    active={active} makeSdk={makeSdk} onReconnect={undefined} />;
  const app = render(tree('other'));
  const observer = screen.getByTestId('observer');
  expect(observer).not.toBeVisible();
  expect(observer).toHaveTextContent('false');
  app.rerender(tree(schedule.view));
  expect(screen.getByTestId('observer')).toBe(observer);
  expect(observer).toBeVisible();
  observer.click();
  expect(navigate).toHaveBeenCalledExactlyOnceWith(schedule.view);
  app.rerender(tree('other',false));
  expect(screen.getByTestId('observer')).toBeDisabled();
  expect(screen.queryByTestId('schedule')).toBeNull();
});
