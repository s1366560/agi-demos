import type { ComponentType } from 'react';
import type { PluginUiSdk } from '@agistack/plugin-ui-sdk';
import type { FrameBoot } from './types';

/** Supplied by a host component, never selected by a message or manifest. */
export type FrameChannel = {
  kind: string;
  state?: unknown;
  connect?:(send:(data:unknown)=>void,signal:AbortSignal,frame:HTMLIFrameElement)=>void;
  request?:(method:string,args:unknown[],gesture:boolean)=>unknown;
};

export type GuestEnvironment = {
  sdk:PluginUiSdk;
  module:Record<string,any>;
  boot:FrameBoot;
  send:(method:string,...args:unknown[])=>void;
  request:<T>(method:string,...args:unknown[])=>Promise<T>;
  getState:()=>unknown;
  render:()=>void;
};
export type GuestExtension = {
  Component?:ComponentType<any>;
  Outlet?:import('@agistack/plugin-ui-sdk').UiSurface['Outlet'];
  receive?:(data:unknown)=>void;
};

export function endpoint(kind:string|undefined, read:()=>FrameChannel|undefined) {
  return (method:unknown,args:unknown,gesture:boolean)=>{
    const current = read();
    if (!kind || current?.kind !== kind || !current.request || typeof method !== 'string' ||
        method.length > 96 || !Array.isArray(args) || args.length > 16) throw Error('Invalid frame operation');
    return current.request(method,args,gesture);
  };
}
