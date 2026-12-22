import type { LayoutAccess } from './layoutAccess';
import type { RightbarLayoutProps, RightbarTabProps } from '@agistack/plugin-ui-sdk';

export interface Box { x:number; y:number; width:number; height:number }
export type Surface = 'title' | 'guide' | 'body';
export type Region = 'right'|'bottom'|'overlay';
export interface Seat extends Box {
  entry:string;
  surface:Surface;
  tab:Omit<RightbarTabProps,'focus'|'update'>;
  region:Region;
  layer:number;
}
export interface Layer extends Box { kind:'menu'|'window'|'panel'; order:number; maximized?:boolean }
export interface LayoutSnapshot { seats:Seat[]; layers:Layer[]; handles?:Box[]; dragging:boolean }
export type LayoutState = Pick<RightbarLayoutProps,'sessionId'|'storageKey'|'compact'|'entries'> & {
  targets:Record<Region,Box|null>;
  saved:{preferences:string|null; layout:string|null};
  canReplace:boolean;
};

export const seatKey = (entry:string, id:string, surface:Surface) => JSON.stringify([entry,id,surface]);
export function box(r:Box):Box {
  return {x:r.x,y:r.y,width:r.width,height:r.height};
}
export const valid = (r:unknown):r is Box => !!r && typeof r === 'object' &&
  Object.values(box(r as Box)).every(n=>Number.isFinite(n) && Math.abs(n)<100000) &&
  (r as Box).width >= 0 && (r as Box).height >= 0;

export function intersect(a:Box, b:Box) {
  const x = Math.max(a.x,b.x), y = Math.max(a.y,b.y);
  return {x,y,width:Math.max(0,Math.min(a.x+a.width,b.x+b.width)-x),
    height:Math.max(0,Math.min(a.y+a.height,b.y+b.height)-y)};
}
function without(a:Box, b:Box) {
  const r = intersect(a,b);
  if (!r.width || !r.height) return [a];
  return [
    {x:a.x,y:a.y,width:a.width,height:r.y-a.y},
    {x:a.x,y:r.y+r.height,width:a.width,height:a.y+a.height-r.y-r.height},
    {x:a.x,y:r.y,width:r.x-a.x,height:r.height},
    {x:r.x+r.width,y:r.y,width:a.x+a.width-r.x-r.width,height:r.height},
  ].filter(piece=>piece.width>0 && piece.height>0);
}

// Union of shell-selected rectangles. Empty space, host controls, and higher
// windows must remain outside hit testing as well as painting.
export function clip(regions:Box[], blocked:Box[]=[], origin={x:0,y:0}) {
  let pieces=regions.filter(r=>r.width>0 && r.height>0);
  for (const b of blocked) {
    pieces=pieces.flatMap(r=>without(r,b));
    if (pieces.length>512) return 'inset(100%)';
  }
  const path=pieces.map(r=>{
    const x=r.x-origin.x, y=r.y-origin.y;
    return 'M'+x+' '+y+'h'+r.width+'v'+r.height+'h-'+r.width+'Z';
  }).join(' ');
  return path ? "path('"+path+"')" : 'inset(100%)';
}

export const empty:LayoutSnapshot={seats:[],layers:[],dragging:false};

// React reorders keyed siblings by reinserting their DOM nodes. Reinserting a
// live iframe destroys its document, so only move the seats geometrically.
export function place(previous:LayoutSnapshot, next:LayoutSnapshot):LayoutSnapshot {
  const key=(s:Seat)=>seatKey(s.entry,s.tab.id,s.surface);
  const pending=new Map(next.seats.map(seat=>[key(seat),seat]));
  const seats:Seat[]=[];
  for (const prior of previous.seats) {
    const current=pending.get(key(prior));
    if (current) {seats.push(current);pending.delete(key(prior));}
  }
  return {...next,seats:[...seats,...pending.values()]};
}

export function snapshot(raw:unknown, state:LayoutState, gesture:boolean, access?:LayoutAccess, liveMenu=false):LayoutSnapshot | undefined {
  const data=raw as LayoutSnapshot;
  if (!data || !Array.isArray(data.seats) || !Array.isArray(data.layers) ||
      data.seats.length>256 || data.layers.length>32) return;
  const seats:Seat[]=[];
  const unique = new Set<string>();
  for (const row of data.seats) {
    if (!valid(row) || !['body','guide','title'].includes(row.surface) ||
        !['right','bottom','overlay'].includes(row.region) || !Number.isSafeInteger(row.layer)) return;
    const {entry,tab,surface,region}=row;
    const spec=state.entries.find(item=>item.id===entry);
    if (!spec || !tab || typeof tab.id!=='string' || !tab.id || tab.id.length>8192 ||
        !Number.isSafeInteger(tab.revision) || typeof tab.visible!=='boolean') continue;
    if ((surface==='guide' && !spec.hasGuide) || (surface==='title' && !spec.hasTitle)) continue;
    if (surface!=='guide' && region!=='overlay' && !spec.locations.includes(region)) continue;
    const key=seatKey(entry,tab.id,surface);
    if (unique.has(key)) continue;
    unique.add(key);
    seats.push({...box(row),entry,surface,region,layer:row.layer,
      tab:{id:tab.id,revision:tab.revision,params:tab.params,visible:tab.visible}});
  }
  const layers:Layer[]=[];
  const compact=state.compact || window.innerWidth<768;
  for (const r of data.layers) {
    if (!valid(r) || !Number.isSafeInteger(r.order) || !state.targets.overlay) continue;
    if (r.order<=0 || r.order>32 || layers.some(l=>l.order===r.order)) continue;
    if (r.kind==='menu') {
      if ((!gesture && !liveMenu) || r.width>420 || r.height>780 || layers.some(l=>l.kind==='menu')) continue;
    } else {
      const body=seats.find(s=>s.layer===r.order && s.region==='overlay' && s.surface==='body' &&
          state.entries.some(e=>e.id===s.entry && e.locations.includes('float')));
      if (r.kind==='window' && !body || r.kind==='panel' && layers.some(l=>l.kind==='panel')) continue;
      if (!access?.layer(r,body,state.targets.overlay,compact,gesture)) continue;
    }
    layers.push({...intersect(r,state.targets.overlay),kind:r.kind,order:r.order});
  }
  // Handles can only subtract from a tab's surface, never enlarge the
  // layout's paint or hit-test area. Limit both count and thickness.
  const handles=Array.isArray(data.handles) ? data.handles.slice(0,16)
    .filter(h=>valid(h) && (h.width<=12 || h.height<=12 || (h.width<=24 && h.height<=24))).map(box) : [];
  return {seats,layers,...(handles.length ? {handles}:{}),dragging:data.dragging===true};
}
