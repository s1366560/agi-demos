import type { HostRuntimeBridgeApi, PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { RetainedView } from './retainedViews';

type Views = {schedule?:RetainedView; flow?:RetainedView};

// Each observer keeps its own lease, notification channel and React context.
// Only the active page creates interactive panels. Neither plugin holds the
// other plugin's DOM, callback namespace, or SDK.
export function ScheduleSurfaces({views:{schedule,flow},active,makeSdk,onReconnect}:{
  views:Views;
  active?:string;
  makeSdk:(id:string)=>PluginUiSdk;
  onReconnect:HostRuntimeBridgeApi['onReconnect'];
}) {
  if (!schedule && !flow) return null;
  const visible = !!schedule && active === schedule.view;
  return <div className="workspace-body" style={{display:visible?'flex':'none',flexDirection:'column',overflow:'auto'}}>
    {schedule && <div key={schedule.key} style={{display:'flex',flex:'1 0 420px'}}>
      <schedule.Component sdk={makeSdk(schedule.id)} onReconnect={onReconnect} viewMounted={visible} />
    </div>}
    {flow && <div key={flow.key + '/' + !!schedule} style={{display:'flex',flex:'1 0 320px'}}>
      <flow.Component sdk={makeSdk(flow.id)} onReconnect={onReconnect} viewMounted={visible}
        open={schedule ? () => makeSdk(flow.id).ui.navigate(schedule.view) : undefined} />
    </div>}
  </div>;
}
