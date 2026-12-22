import { seatKey, type Box, type Layer, type Seat } from './layoutGeometry';

const schema='agistack.host-layout.1';

function stored(raw:string|null) {
  try { return JSON.parse(raw ?? 'null'); } catch { return null; }
}

type Permit = {windows:string[];dock:boolean};

/** Keep the host's grants outside the plugin-controlled payload. The host
 * writes this envelope even when an alternative layout uses a custom schema.
 * Older records predate sandboxed layouts and only restore scoped tab ids. */
function restore(raw:string|null) {
  const data=stored(raw);
  if (data?.schema===schema && Array.isArray(data.windows)) {
    return {layout:JSON.stringify(data.layout),dock:data.dock===true,windows:data.windows as string[]};
  }
  const windows:string[]=[];
  if (Array.isArray(data?.tabs)) for (const tab of data.tabs.slice(0,256)) {
    if (tab?.location==='float' && typeof tab.entryId==='string' && typeof tab.id==='string')
      windows.push(seatKey(tab.entryId,tab.id,'body'));
  }
  return {layout:raw,dock:data?.right?.open===true || data?.bottom?.open===true,windows};
}

export function layoutAccess(raw:string|null) {
  const {layout,windows,dock}=restore(raw);
  const allowed=new Set(windows);
  const full=new Set<string>();
  let panel=dock;
  let fullscreen=false;
  let hostOpen:string|undefined;
  function authorize(key:string) {
    return allowed.has(key) && key.length<=16384;
  }
  return {
    layout,
    navigate(entry?:string) {panel=true;hostOpen=entry;},
    present(expanded:boolean,maximized:boolean,bottom:number,gesture:boolean) {
      if (gesture) panel=expanded || bottom>0;
      fullscreen=maximized && expanded && (fullscreen || gesture);
      return fullscreen;
    },
    close(entry:string,id:string) {
      const key=seatKey(entry,id,'body');
      allowed.delete(key);
      full.delete(key);
    },
    layer(layer:Layer,seat:Seat|undefined,area:Box,compact:boolean,gesture:boolean) {
      if (layer.kind==='panel') return compact && (gesture || panel);
      if (layer.kind!=='window' || !seat || !seat.tab.visible) return false;
      const key=seatKey(seat.entry,seat.tab.id,'body');
      const fromHost=hostOpen===seat.entry;
      if (!gesture && !fromHost && !authorize(key)) return false;
      // Full-size panels require another active gesture, except on mobile.
      // Restoring a floating tab never implicitly restores maximization.
      const maximized=layer.maximized===true;
      if (maximized && !compact && !gesture && !full.has(key)) return false;
      if (!compact && !maximized && (layer.width>Math.min(2048,area.width*0.92) ||
          layer.height>Math.min(1440,Math.max(460,area.height*0.92)))) return false;
      if (fromHost) hostOpen=undefined;
      if (maximized && !compact) full.add(key); else full.delete(key);
      if (allowed.size<256) allowed.add(key);
      return true;
    },
    encode(value:unknown) {
      const permit:Permit={windows:[...allowed],dock:panel};
      return JSON.stringify({schema,...permit,layout:value});
    },
  };
}

export type LayoutAccess=ReturnType<typeof layoutAccess>;
