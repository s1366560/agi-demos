import type { PluginUiSdk, PluginScope } from '@agistack/plugin-ui-sdk';
import type { frameResources } from './resources';

export type FrameBoot = {
  type:'agistack:frame';
  entry:string;
  channel?:string;
  channelState?:unknown;
  plugin:string;
  providerPort?:string;
  slot?:string;
  version?:string;
  hydrationPort?:string;
  theme:string;
  config:unknown;
  name:string;
  inline:boolean;
  surface:'views'|'settings'|'slot';
  props: Record<string,unknown>;
  execution: PluginUiSdk['execution'];
  principal: ReturnType<PluginUiSdk['auth']['getPrincipal']>;
  scope: PluginScope;
  commands:string[];
  resources:Awaited<ReturnType<typeof frameResources>>;
};
